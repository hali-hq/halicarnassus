//! Conversation metadata and ordered transcript items share one transaction.
//! A schema version of zero is importable only when the database is empty.
use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    path::Path,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context as _, Result, bail, ensure};
use futures::executor::block_on;
use serde_json::Value;
use turso::{Builder, Connection, Database, transaction::TransactionBehavior};

use super::{Index, ThreadPayload, ThreadSnapshot, ThreadWrite};

static DATABASE: OnceLock<Database> = OnceLock::new();
static TURNS_REVISION: AtomicU64 = AtomicU64::new(1);

/// Monotonic counter bumped whenever committed thread/turn usage data changes.
pub fn turns_revision() -> u64 {
    TURNS_REVISION.load(Ordering::Acquire)
}

fn bump_turns_revision() {
    TURNS_REVISION.fetch_add(1, Ordering::Release);
}
pub const NAME: &str = "conversations.sqlite";
const HANDBACK: &str = "[Subagent hand-back]";
const REQUIRES_ACCOUNTS: &str = "requires:accounts";

/// Older builds check, before restarting in place into a new binary, that
/// it contains this marker for every `requires:<feature>` the store has.
/// This build opens stores marked `requires:accounts`, so it carries the
/// marker, or such a build would refuse to restart into it. It can go once
/// no build from before the simple accounts (#438) is still running.
#[used]
static FEATURE_MARKERS: [&str; 1] = ["hal-store-feature=accounts;"];

pub(super) const TURNS_SCHEMA: &str = "CREATE TABLE turns(
  thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
  turn_index INTEGER NOT NULL,
  turn_id TEXT NOT NULL,
  user_item_id INTEGER,
  end_item_id INTEGER,
  provider TEXT NOT NULL,
  requested_model TEXT,
  resolved_model TEXT,
  models TEXT,
  effort TEXT,
  status TEXT NOT NULL,
  submitted_at_ms INTEGER,
  dispatched_at_ms INTEGER,
  first_response_at_ms INTEGER,
  ended_at_ms INTEGER,
  activity_at INTEGER,
  token_coverage TEXT NOT NULL,
  tokens_measured INTEGER NOT NULL,
  usd_coverage TEXT NOT NULL,
  usd_measured INTEGER NOT NULL,
  input_tokens INTEGER,
  output_tokens INTEGER,
  cache_read_tokens INTEGER,
  cache_written_5m_tokens INTEGER,
  cache_written_1h_tokens INTEGER,
  total_tokens INTEGER,
  main_input_tokens INTEGER,
  main_output_tokens INTEGER,
  main_cache_read_tokens INTEGER,
  main_cache_written_5m_tokens INTEGER,
  main_cache_written_1h_tokens INTEGER,
  sub_input_tokens INTEGER,
  sub_output_tokens INTEGER,
  sub_cache_read_tokens INTEGER,
  sub_cache_written_5m_tokens INTEGER,
  sub_cache_written_1h_tokens INTEGER,
  cost_usd REAL,
  main_cost_usd REAL,
  sub_cost_usd REAL,
  saved_usd REAL,
  request_count INTEGER NOT NULL,
  main_request_count INTEGER NOT NULL,
  sub_request_count INTEGER NOT NULL,
  tool_call_count INTEGER NOT NULL,
  PRIMARY KEY(thread_id,turn_index),
  UNIQUE(thread_id,turn_id)
);
CREATE INDEX turns_activity_provider ON turns(activity_at,provider);
CREATE INDEX turns_turn_id ON turns(turn_id);";

pub fn initialize(dir: &Path) -> Result<Index> {
    let (db, index, fresh) = block_on(open(dir))?;
    ensure!(DATABASE.set(db).is_ok(), "conversation store already initialized");
    super::FIRST_RUN.get_or_init(|| fresh);
    Ok(index)
}

pub(super) fn database() -> Result<&'static Database> {
    DATABASE.get().context("conversation store is not open")
}

/// How long a write waits for another one to finish before it fails.
pub(super) const WRITE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Reusable writer connection kept alongside [`WRITE`] so routine autosaves
/// don't open a new SQLite connection and re-run PRAGMAs every 750 ms.
pub(super) struct WriterCache {
    conn: Option<Connection>,
}

impl WriterCache {
    async fn run<T>(
        &mut self,
        db: &Database,
        f: impl AsyncFnOnce(&mut Connection) -> Result<T>,
    ) -> Result<T> {
        let mut conn = match self.conn.take() {
            Some(conn) => conn,
            None => writer(db).await?,
        };
        let res = f(&mut conn).await;
        if res.is_ok() {
            self.conn = Some(conn);
        }
        res
    }

    fn invalidate(&mut self) {
        self.conn = None;
    }
}

/// Held around every write in this process. SQLite (and Turso) let one
/// transaction write at a time; a save that met the pricing backfill at
/// startup failed with "database is locked". Turso's own wait for the lock
/// spins a core, so writers here queue on this mutex instead.
static WRITE: std::sync::Mutex<WriterCache> = std::sync::Mutex::new(WriterCache { conn: None });

fn is_global_db(db: &Database) -> bool {
    DATABASE.get().is_some_and(|global| std::ptr::eq(db, global))
}

/// Wait for this process's other writes to finish. Take it before
/// [`writer`]'s transactions, outside the async block.
pub(super) fn write_lock() -> std::sync::MutexGuard<'static, WriterCache> {
    WRITE.lock().unwrap_or_else(|poisoned| {
        let mut guard = poisoned.into_inner();
        guard.invalidate();
        guard
    })
}

/// A connection for writing. A write transaction takes the database's lock
/// when it begins (a deferred one that read first can't wait its turn). If
/// something outside [`write_lock`] holds it, the transaction waits up to
/// [`WRITE_LOCK_WAIT`] (spinning) rather than failing at once.
async fn writer(db: &Database) -> Result<Connection> {
    let mut c = db.connect()?;
    c.set_transaction_behavior(TransactionBehavior::Immediate);
    c.busy_timeout(WRITE_LOCK_WAIT)?;
    c.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL; PRAGMA fullfsync=ON;")
        .await?;
    Ok(c)
}

/// Persist the downgrade guard before acknowledging account data that needs it.
/// Call from a background task. The marker lives in SQLite with the data it
/// protects, so reopening the store or restoring a database backup keeps it.
#[expect(dead_code, reason = "this build reads stores marked so; nothing marks one yet")]
pub fn require_accounts() -> Result<()> {
    let mut cache = write_lock();
    let db = database()?;
    block_on(cache.run(db, async |conn| record_requirement_on(conn, REQUIRES_ACCOUNTS).await))
}

async fn record_requirement_on(conn: &Connection, key: &str) -> Result<()> {
    conn.execute("INSERT INTO settings VALUES (?, '1') ON CONFLICT(key) DO NOTHING", [key]).await?;
    Ok(())
}

#[cfg(test)]
async fn record_requirement(db: &Database, key: &str) -> Result<()> {
    let conn = writer(db).await?;
    record_requirement_on(&conn, key).await
}

async fn check_requirements(conn: &Connection) -> Result<()> {
    // Accounts (#438) this build understands: an earlier build marked stores
    // with them.
    let mut rows = conn
        .query(
            "SELECT key FROM settings WHERE key GLOB 'requires:*' AND key <> ? ORDER BY key \
             LIMIT 1",
            [REQUIRES_ACCOUNTS],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        let key: String = row.get(0)?;
        let feature = key.trim_start_matches("requires:");
        bail!("This data needs a newer Halicarnassus (required feature: {feature}).");
    }
    Ok(())
}

async fn open(dir: &Path) -> Result<(Database, Index, bool)> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(NAME);
    let db = Builder::new_local(path.to_str().context("invalid database path")?).build().await?;
    let mut conn = writer(&db).await?;
    let mut rows = conn.query("PRAGMA user_version", ()).await?;
    let version: i64 = rows.next().await?.context("missing schema version")?.get(0)?;
    drop(rows);
    // Both existing schemas have settings. Check before migration, backups
    // or index repair can change a database this build cannot understand.
    if matches!(version, 1 | 2) {
        check_requirements(&conn).await?;
    }
    let fresh = match version {
        2 => false,
        1 => {
            let tx = conn.transaction().await?;
            tx.execute_batch(TURNS_SCHEMA).await?;
            let mut ids = Vec::new();
            let mut rows = tx.query("SELECT id FROM threads", ()).await?;
            loop {
                let next = rows.next().await?;
                let Some(row) = next else { break };
                ids.push(row.get::<String>(0)?);
            }
            drop(rows);
            for id in &ids {
                let meta = read_metadata(&tx, id).await?;
                if let Some(meta) = meta {
                    let items = read_turn_items(&tx, id).await?;
                    sync_turns_rows(&tx, id, &meta, &items).await?;
                }
            }
            tx.execute("PRAGMA user_version=2", ()).await?;
            tx.commit().await?;
            false
        }
        0 => {
            let tx = conn.transaction().await?;
            let mut existing =
                tx.query("SELECT name FROM sqlite_schema WHERE type='table' LIMIT 1", ()).await?;
            ensure!(existing.next().await?.is_none(), "unrecognized conversation database");
            drop(existing);
            tx.execute_batch(
                "CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                CREATE TABLE threads(id TEXT PRIMARY KEY, metadata TEXT NOT NULL);
                CREATE TABLE items(thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
                  position INTEGER NOT NULL, item_id INTEGER NOT NULL, payload TEXT NOT NULL,
                  PRIMARY KEY(thread_id,position), UNIQUE(thread_id,item_id));",
            )
            .await?;
            tx.execute_batch(TURNS_SCHEMA).await?;
            let fresh = import(&tx, dir).await?;
            tx.execute("PRAGMA user_version=2", ()).await?;
            if !fresh {
                tx.execute("INSERT INTO settings VALUES ('import_backup_pending','1')", ()).await?;
            }
            tx.commit().await?;
            fresh
        }
        n => bail!("unsupported conversation database version {n}"),
    };
    if conn
        .query("SELECT 1 FROM settings WHERE key='import_backup_pending'", ())
        .await?
        .next()
        .await?
        .is_some()
    {
        // Keep the exact imported database before any application save.
        // Only this startup connection can write while the host initializes.
        let mut result = conn.query("PRAGMA wal_checkpoint(TRUNCATE)", ()).await?;
        let status = result.next().await?.context("missing checkpoint status")?;
        ensure!(status.get::<i64>(0)? == 0, "migration checkpoint busy");
        drop(result);
        let backup = dir.join("conversations.imported.sqlite");
        let temporary = dir.join("conversations.imported.sqlite.tmp");
        fs::copy(&path, &temporary).context("backing up the imported conversations")?;
        // Writable: Windows flushes only a file open for writing.
        fs::OpenOptions::new()
            .write(true)
            .open(&temporary)
            .and_then(|file| file.sync_all())
            .with_context(|| format!("syncing {}", temporary.display()))?;
        fs::rename(&temporary, &backup)
            .with_context(|| format!("renaming {} to {}", temporary.display(), backup.display()))?;
        conn.execute("DELETE FROM settings WHERE key='import_backup_pending'", ()).await?;
    }
    let index = index_text(&conn).await?;
    let mut index: Index = serde_json::from_str(&index)?;
    if let Err(err) = backfill_archived_parents(&mut conn, &mut index).await {
        log!("[store] backfilling archived parents: {err:#}");
    }
    Ok((db, index, fresh))
}

const ARCHIVED_PARENTS_BACKFILLED: &str = "archived_parents_backfilled";

/// Fill `parent` on archived entries saved before [`ArchivedEntry::parent`] was
/// recorded, once per database (persisting the filled index and recording a
/// settings marker so later startups skip the scan).
async fn backfill_archived_parents(c: &mut Connection, index: &mut Index) -> Result<()> {
    let already_done = c
        .query("SELECT 1 FROM settings WHERE key=?", [ARCHIVED_PARENTS_BACKFILLED])
        .await?
        .next()
        .await?
        .is_some();
    if already_done {
        return Ok(());
    }
    let mut changed = false;
    if index.archived.iter().any(|a| a.parent.is_none()) {
        let mut parents = std::collections::HashMap::<String, crate::thread::ThreadParent>::new();
        let mut rows = c
            .query(
                "SELECT t.id, json_extract(t.metadata, '$.parent')
                 FROM threads t
                 WHERE t.id IN (
                   SELECT json_extract(a.value, '$.id')
                   FROM settings s, json_each(s.value, '$.archived') a
                   WHERE s.key = 'index'
                 )
                 AND json_extract(t.metadata, '$.parent') IS NOT NULL",
                (),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            let id: String = row.get(0)?;
            let raw: String = row.get(1)?;
            if let Ok(parent) = serde_json::from_str(&raw) {
                parents.insert(id, parent);
            }
        }
        drop(rows);
        for entry in &mut index.archived {
            if entry.parent.is_none()
                && let Some(parent) = parents.get(&entry.id)
            {
                entry.parent = Some(parent.clone());
                changed = true;
            }
        }
    }
    let tx = c.transaction().await?;
    if changed {
        let encoded = serde_json::to_string(index)?;
        tx.execute("INSERT OR REPLACE INTO settings VALUES ('index', ?)", [encoded]).await?;
    }
    tx.execute("INSERT OR REPLACE INTO settings VALUES (?, '1')", [ARCHIVED_PARENTS_BACKFILLED])
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn index_text(c: &Connection) -> Result<String> {
    Ok(c.query("SELECT value FROM settings WHERE key='index'", ())
        .await?
        .next()
        .await?
        .context("missing project index")?
        .get(0)?)
}

async fn import(c: &Connection, dir: &Path) -> Result<bool> {
    let index = match fs::read_to_string(dir.join("index.json")) {
        Ok(text) => Some(text),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => return Err(err.into()),
    };
    let fresh = index.is_none();
    let index = index.unwrap_or(serde_json::to_string(&Index::default())?);
    let parsed: Index = serde_json::from_str(&index).context("reading legacy project index")?;
    c.execute("INSERT INTO settings VALUES ('index',?)", [index.as_str()]).await?;
    ensure!(index_text(c).await? == index, "project index verification failed");

    let threads = dir.join("threads");
    let entries = match fs::read_dir(&threads) {
        Ok(entries) => Some(entries),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => return Err(err).with_context(|| format!("reading {}", threads.display())),
    };
    for entry in entries.into_iter().flatten() {
        let path = entry.with_context(|| format!("reading {}", threads.display()))?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let id = path.file_stem().and_then(|s| s.to_str()).context("invalid thread filename")?;
        ensure!(!fresh, "found legacy threads but index.json is missing");
        let source = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        let document: Value = serde_json::from_slice(&source)
            .with_context(|| format!("parsing {}", path.display()))?;
        ensure!(document["id"].as_str() == Some(id), "thread ID mismatch in {}", path.display());
        let _: ThreadSnapshot = serde_json::from_value(document.clone())
            .with_context(|| format!("unsupported thread {id}"))?;
        put(c, &ThreadWrite::new(id.to_owned(), source)).await?;
        ensure!(
            document == read_document(c, id).await?.context("missing imported thread")?,
            "verification failed for thread {id}"
        );
    }
    for id in parsed
        .projects
        .iter()
        .flat_map(|p| p.threads.iter())
        .chain(parsed.archived.iter().map(|a| &a.id))
    {
        ensure!(
            c.query("SELECT 1 FROM threads WHERE id=?", [id.as_str()])
                .await?
                .next()
                .await?
                .is_some(),
            "missing legacy thread {id}"
        );
    }
    Ok(fresh)
}

async fn read_metadata(c: &Connection, id: &str) -> Result<Option<Value>> {
    let mut rows = c.query("SELECT metadata FROM threads WHERE id=?", [id]).await?;
    let Some(row) = rows.next().await? else { return Ok(None) };
    Ok(Some(serde_json::from_str(&row.get::<String>(0)?)?))
}

async fn read_document(c: &Connection, id: &str) -> Result<Option<Value>> {
    let Some(mut document) = read_metadata(c, id).await? else { return Ok(None) };
    document["items"] = Value::Array(read_items(c, id).await?);
    Ok(Some(document))
}

async fn read_items<T: serde::de::DeserializeOwned>(c: &Connection, id: &str) -> Result<Vec<T>> {
    let mut items = Vec::new();
    let mut rows = c
        .query("SELECT position,payload FROM items WHERE thread_id=? ORDER BY position", [id])
        .await?;
    while let Some(row) = rows.next().await? {
        ensure!(usize::try_from(row.get::<i64>(0)?)? == items.len(), "missing item in thread {id}");
        items.push(serde_json::from_str(&row.get::<String>(1)?)?);
    }
    Ok(items)
}

/// Slim item projection for `sync_turns`: ignores `Assistant`, `Thinking`,
/// `Notice`, and `Tool` bodies without allocating strings or maps.
#[derive(serde::Deserialize)]
struct TurnItemRow {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    at: Option<u64>,
    #[serde(default)]
    turn_id: Option<String>,
    #[serde(default)]
    kind: Option<TurnItemKind>,
}

impl TurnItemRow {
    fn affects_turns(&self) -> bool {
        self.kind
            .as_ref()
            .is_some_and(|k| k.user.is_some() || k.tool.is_some() || k.turn_end.is_some())
    }
}

#[derive(serde::Deserialize)]
struct TurnItemKind {
    #[serde(rename = "User", default)]
    user: Option<TurnUserRow>,
    #[serde(rename = "Tool", default)]
    tool: Option<serde::de::IgnoredAny>,
    #[serde(rename = "TurnEnd", default)]
    turn_end: Option<TurnEndRow>,
}

#[derive(serde::Deserialize)]
struct TurnUserRow {
    #[serde(default)]
    text: Option<String>,
}

#[derive(serde::Deserialize)]
struct TurnEndRow {
    #[serde(default)]
    turn_cost: Option<f64>,
    #[serde(default)]
    result: Option<TurnEndResultRow>,
}

#[derive(serde::Deserialize)]
struct TurnEndResultRow {
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    is_error: Option<bool>,
    #[serde(default)]
    subtype: Option<String>,
}

/// Read only the turn-relevant item fields for `sync_turns` using slim
/// deserialization (`TurnItemRow`), skipping `Assistant`, `Thinking`, `Notice`,
/// and `Tool` bodies without allocating any `serde_json::Value` DOMs.
async fn read_turn_items(c: &Connection, id: &str) -> Result<Vec<TurnItemRow>> {
    let mut items = Vec::new();
    let mut rows =
        c.query("SELECT payload FROM items WHERE thread_id=? ORDER BY position", [id]).await?;
    while let Some(row) = rows.next().await? {
        let parsed: TurnItemRow = serde_json::from_str(&row.get::<String>(0)?)?;
        if parsed.affects_turns() {
            items.push(parsed);
        }
    }
    Ok(items)
}

/// Reads of one saved transcript. Clones share the database, while each
/// read opens its own connection (including on a background executor).
#[derive(Clone)]
pub struct ThreadReader {
    id: String,
    db: Database,
}

/// Delete item `item` of thread `thread` from the database in `dir` behind
/// the app's back, so its saved count no longer matches.
#[cfg(test)]
pub(crate) fn delete_item_for_test(dir: &Path, thread: &str, item: u64) {
    let (db, _, _) = block_on(open(dir)).unwrap();
    let c = db.connect().unwrap();
    let item = i64::try_from(item).unwrap();
    block_on(c.execute("DELETE FROM items WHERE thread_id=? AND item_id=?", (thread, item)))
        .unwrap();
}

/// Break item `item` of thread `thread` in the database in `dir`: its
/// payload no longer reads as an item.
#[cfg(test)]
pub(crate) fn corrupt_item_for_test(dir: &Path, thread: &str, item: u64) {
    let (db, _, _) = block_on(open(dir)).unwrap();
    let c = db.connect().unwrap();
    let item = i64::try_from(item).unwrap();
    block_on(c.execute(
        "UPDATE items SET payload='not an item' WHERE thread_id=? AND item_id=?",
        (thread, item),
    ))
    .unwrap();
}

/// A reader of thread `doc` (its JSON, with `id` and `items`), saved in a
/// new database under `dir`, as a restore at launch finds it.
#[cfg(test)]
pub(crate) fn reader_for_test(dir: &Path, doc: &Value) -> ThreadReader {
    let (db, _, _) = block_on(open(dir)).unwrap();
    let id = doc["id"].as_str().unwrap().to_owned();
    let write = ThreadWrite::new(id.clone(), serde_json::to_vec(doc).unwrap());
    block_on(commit(&db, &[&write], &[], None)).unwrap();
    ThreadReader { id, db }
}

impl ThreadReader {
    pub fn new(id: &str) -> Result<Self> {
        Ok(Self { id: id.to_owned(), db: database()?.clone() })
    }

    /// Count using the thread/position index without reading payloads.
    pub fn header(&self) -> Result<Option<(ThreadSnapshot, usize)>> {
        block_on(async {
            let c = self.db.connect()?;
            let mut rows = c
                .query(
                    "SELECT metadata, (SELECT COUNT(*) FROM items WHERE thread_id=threads.id)
                 FROM threads WHERE id=?",
                    [self.id.as_str()],
                )
                .await?;
            let Some(row) = rows.next().await? else { return Ok(None) };
            let snapshot: ThreadSnapshot = serde_json::from_str(&row.get::<String>(0)?)?;
            ensure!(
                snapshot.id == self.id && snapshot.items.is_empty(),
                "invalid thread metadata for {}",
                self.id
            );
            let count = usize::try_from(row.get::<i64>(1)?)?;
            Ok(Some((snapshot, count)))
        })
    }

    pub fn item_ids(&self) -> Result<Vec<u64>> {
        block_on(async {
            let c = self.db.connect()?;
            let mut rows = c
                .query(
                    "SELECT item_id FROM items WHERE thread_id=? ORDER BY position",
                    [self.id.as_str()],
                )
                .await?;
            let mut ids = Vec::new();
            while let Some(row) = rows.next().await? {
                ids.push(u64::try_from(row.get::<i64>(0)?)?);
            }
            Ok(ids)
        })
    }

    pub fn items(&self) -> Result<Vec<crate::thread::Item>> {
        block_on(read_items(&self.db.connect()?, &self.id))
    }

    /// Its last `count` items, oldest first: what a pane draws while the
    /// rest of a long transcript loads.
    pub fn tail(&self, count: usize) -> Result<Vec<crate::thread::Item>> {
        block_on(async {
            let c = self.db.connect()?;
            let mut rows = c
                .query(
                    "SELECT payload FROM items WHERE thread_id=? ORDER BY position DESC LIMIT ?",
                    (self.id.as_str(), i64::try_from(count)?),
                )
                .await?;
            let mut items = Vec::new();
            while let Some(row) = rows.next().await? {
                items.push(serde_json::from_str(&row.get::<String>(0)?)?);
            }
            items.reverse();
            Ok(items)
        })
    }
}

/// Load headers `(ThreadSnapshot, item_count)` for `ids` in one batched SQLite
/// query on one connection, keyed by thread id. A corrupt row is stored as
/// `Err` under its id so other threads still restore.
pub fn load_headers(ids: &[&str]) -> Result<HashMap<String, Result<(ThreadSnapshot, usize)>>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    load_headers_in(database()?, ids)
}

pub(super) fn load_headers_in(
    db: &Database,
    ids: &[&str],
) -> Result<HashMap<String, Result<(ThreadSnapshot, usize)>>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    block_on(async {
        let c = db.connect()?;
        let mut out = HashMap::with_capacity(ids.len());
        // Chunk to stay comfortably below SQLite's bind parameter limit.
        for chunk in ids.chunks(500) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT id, metadata, (SELECT COUNT(*) FROM items WHERE thread_id=threads.id) \
                 FROM threads WHERE id IN ({placeholders})"
            );
            let params: Vec<turso::Value> =
                chunk.iter().map(|id| turso::Value::Text((*id).to_owned())).collect();
            let mut rows = c.query(&sql, params).await?;
            while let Some(row) = rows.next().await? {
                let id: String = row.get(0)?;
                let parsed = (|| -> Result<(ThreadSnapshot, usize)> {
                    let snapshot: ThreadSnapshot = serde_json::from_str(&row.get::<String>(1)?)?;
                    ensure!(
                        snapshot.id == id && snapshot.items.is_empty(),
                        "invalid thread metadata for {id}"
                    );
                    let count = usize::try_from(row.get::<i64>(2)?)?;
                    Ok((snapshot, count))
                })();
                out.insert(id, parsed);
            }
        }
        Ok(out)
    })
}

pub(super) fn load(id: &str) -> Result<Option<ThreadSnapshot>> {
    let db = database()?;
    block_on(async {
        let mut c = db.connect()?;
        let tx = c.transaction().await?;
        let doc = read_document(&tx, id).await?;
        tx.commit().await?;
        doc.map(serde_json::from_value).transpose().map_err(Into::into)
    })
}

/// Metadata keys that feed [`reconcile_input`].
const TURNS_META_KEYS: [&str; 4] = ["provider", "forked_from_item", "tokens", "turns"];

/// Metadata keys exposed directly by `turn_usage` via `thread_stats`
/// (outside the `turns` table itself).
const THREAD_STATS_META_KEYS: [&str; 2] = ["title", "cwd"];

fn any_meta_key_changed(previous: &Value, current: &Value, keys: &[&str]) -> bool {
    keys.iter().any(|&key| previous[key] != current[key])
}

async fn has_turns(c: &Connection, thread_id: &str) -> Result<bool> {
    let mut rows = c.query("SELECT 1 FROM turns WHERE thread_id=? LIMIT 1", [thread_id]).await?;
    Ok(rows.next().await?.is_some())
}

async fn put_metadata(c: &Connection, id: &str, metadata: &str) -> Result<bool> {
    // A quit/restart collects even unchanged threads. Avoid rewriting
    // their metadata pages, and never recreate a missing transcript.
    let row = c
        .query("SELECT metadata FROM threads WHERE id=?", [id])
        .await?
        .next()
        .await?
        .with_context(|| format!("missing thread {id}"))?;
    let prev_raw = row.get::<String>(0)?;
    if prev_raw == metadata {
        return Ok(false);
    }
    let previous: Value = serde_json::from_str(&prev_raw)?;
    let doc: Value = serde_json::from_str(metadata)?;
    if previous == doc {
        return Ok(false);
    }
    c.execute("UPDATE threads SET metadata=? WHERE id=?", (metadata, id)).await?;
    // Only `TURNS_META_KEYS` feed `reconcile_input`. A rename does
    // not require opening every payload, even if one is unreadable.
    let mut changed = false;
    if any_meta_key_changed(&previous, &doc, &TURNS_META_KEYS) {
        let stored = read_turn_items(c, id).await?;
        changed = sync_turns_rows(c, id, &doc, &stored).await?;
    }
    if !changed
        && any_meta_key_changed(&previous, &doc, &THREAD_STATS_META_KEYS)
        && has_turns(c, id).await?
    {
        changed = true;
    }
    Ok(changed)
}

async fn replaced_suffix_affects_turns(c: &Connection, id: &str, from: usize) -> Result<bool> {
    // Overwriting or truncating an existing User/Tool/TurnEnd item also
    // requires re-reconciling turns even when the new suffix doesn't.
    let mut rows = c
        .query(
            "SELECT payload FROM items WHERE thread_id=? AND position>=?",
            (id, i64::try_from(from)?),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        let raw = row.get::<String>(0)?;
        let affected = serde_json::from_str::<TurnItemRow>(&raw)
            .map_or(true, |payload| payload.affects_turns());
        if affected {
            return Ok(true);
        }
    }
    Ok(false)
}

// The prefix before 'from' was already committed. Each write includes any
// unacknowledged earlier changes, so a newer batch may safely overtake it.
// Returns `true` when rows visible to `turn_usage` actually changed.
async fn put(c: &Connection, w: &ThreadWrite) -> Result<bool> {
    match &w.payload {
        ThreadPayload::Split { metadata, items, has_turn_items } => {
            put_split(c, &w.id, w.from, metadata, items, *has_turn_items).await
        }
        ThreadPayload::Raw(bytes) => {
            let mut doc: Value = serde_json::from_slice(bytes)?;
            ensure!(doc["id"].as_str() == Some(&w.id), "thread ID mismatch");
            let Value::Array(raw_items) = doc["items"].take() else {
                bail!("missing transcript");
            };
            doc["items"] = Value::Array(Vec::new());
            let metadata = doc.to_string();
            let mut items = Vec::with_capacity(raw_items.len());
            let mut has_turn_items = false;
            for item in &raw_items {
                if item_affects_turns(item) {
                    has_turn_items = true;
                }
                let item_id = item["id"].as_i64().context("invalid item ID")?;
                items.push((item_id, item.to_string()));
            }
            put_split(c, &w.id, w.from, &metadata, &items, has_turn_items).await
        }
    }
}

async fn put_split(
    c: &Connection,
    id: &str,
    from: Option<usize>,
    metadata: &str,
    items: &[(i64, String)],
    has_turn_items: bool,
) -> Result<bool> {
    let Some(from) = from else {
        ensure!(items.is_empty(), "metadata write contains items");
        return put_metadata(c, id, metadata).await;
    };
    if from > 0 {
        let prefix = c
            .query(
                "SELECT 1 FROM items WHERE thread_id=? AND position=?",
                (id, i64::try_from(from - 1)?),
            )
            .await?
            .next()
            .await?;
        ensure!(prefix.is_some(), "missing transcript prefix for thread {id}");
    }
    let prev_raw: Option<String> = {
        let mut rows = c.query("SELECT metadata FROM threads WHERE id=?", [id]).await?;
        rows.next().await?.map(|row| row.get::<String>(0)).transpose()?
    };
    let mut parsed_doc: Option<Value> = None;
    let (turns_meta_dirty, stats_meta_dirty) = match prev_raw.as_deref() {
        None => {
            c.execute("INSERT INTO threads(id,metadata) VALUES (?,?)", (id, metadata)).await?;
            (true, false)
        }
        Some(prev) if prev == metadata => (false, false),
        Some(prev) => {
            let prev_val: Value = serde_json::from_str(prev)?;
            let doc_val: Value = serde_json::from_str(metadata)?;
            let result = if prev_val != doc_val {
                c.execute("UPDATE threads SET metadata=? WHERE id=?", (metadata, id)).await?;
                (
                    any_meta_key_changed(&prev_val, &doc_val, &TURNS_META_KEYS),
                    any_meta_key_changed(&prev_val, &doc_val, &THREAD_STATS_META_KEYS),
                )
            } else {
                (false, false)
            };
            parsed_doc = Some(doc_val);
            result
        }
    };
    let resync_turns = from > 0
        && (turns_meta_dirty
            || has_turn_items
            || replaced_suffix_affects_turns(c, id, from).await?);
    {
        c.execute(
            "DELETE FROM items WHERE thread_id=? AND position>=?",
            (id, i64::try_from(from)?),
        )
        .await?;
        let mut insert = c.prepare("INSERT INTO items VALUES (?,?,?,?)").await?;
        for (n, (item_id, payload)) in items.iter().enumerate() {
            insert.execute((id, i64::try_from(from + n)?, *item_id, payload.as_str())).await?;
        }
    }
    let mut changed = if from == 0 {
        let doc = match parsed_doc {
            Some(doc) => doc,
            None => serde_json::from_str(metadata)?,
        };
        let mut rows = Vec::with_capacity(items.len());
        for (_, payload) in items {
            let row: TurnItemRow = serde_json::from_str(payload)?;
            if row.affects_turns() {
                rows.push(row);
            }
        }
        sync_turns_rows(c, id, &doc, &rows).await?
    } else if resync_turns {
        let doc = match parsed_doc {
            Some(doc) => doc,
            None => serde_json::from_str(metadata)?,
        };
        let all_items = read_turn_items(c, id).await?;
        sync_turns_rows(c, id, &doc, &all_items).await?
    } else {
        false
    };
    if !changed && stats_meta_dirty && has_turns(c, id).await? {
        changed = true;
    }
    Ok(changed)
}

fn item_affects_turns(item: &Value) -> bool {
    let Some(kind) = item.get("kind").and_then(Value::as_object) else {
        return false;
    };
    kind.contains_key("User") || kind.contains_key("Tool") || kind.contains_key("TurnEnd")
}

async fn read_turns_rows(c: &Connection, thread_id: &str) -> Result<Vec<Vec<turso::Value>>> {
    let mut existing = Vec::new();
    let mut rows =
        c.query("SELECT * FROM turns WHERE thread_id=? ORDER BY turn_index", [thread_id]).await?;
    let cols = rows.column_count();
    while let Some(row) = rows.next().await? {
        let mut vals = Vec::with_capacity(cols);
        for i in 0..cols {
            vals.push(row.get_value(i)?);
        }
        existing.push(vals);
    }
    Ok(existing)
}

/// Reconcile a thread's turns via the shared [`crate::turn_usage::reconcile`]
/// logic and replace its rows in `turns` inside the caller's transaction only
/// when the resulting rows actually differ. Returns `true` if `turns` changed.
async fn sync_turns_rows(
    c: &Connection,
    thread_id: &str,
    metadata: &Value,
    items: &[TurnItemRow],
) -> Result<bool> {
    let input = reconcile_input_from_rows(thread_id, metadata, items);
    let reconciled = crate::turn_usage::reconcile(&input);
    let mut next_rows = Vec::with_capacity(reconciled.turns.len());
    for turn in &reconciled.turns {
        let total = turn.total_tokens();
        let tok = |n: u64| turn.has_observed_tokens.then_some(n);
        let models_json =
            (!turn.models.is_empty()).then(|| serde_json::to_string(&turn.models)).transpose()?;
        let params = vec![
            turso::Value::Text(thread_id.to_owned()),
            turso::Value::Integer(i64::try_from(turn.turn_index)?),
            turso::Value::Text(turn.turn_id.clone()),
            val_opt_u64(turn.user_item)?,
            val_opt_u64(turn.end_item)?,
            turso::Value::Text(turn.provider.clone()),
            val_opt_str(turn.requested_model.as_deref()),
            val_opt_str(turn.resolved_model.as_deref()),
            val_opt_str(models_json.as_deref()),
            val_opt_str(turn.effort.as_deref()),
            turso::Value::Text(turn.status.as_str().to_owned()),
            val_opt_u64(turn.submitted_at_ms)?,
            val_opt_u64(turn.dispatched_at_ms)?,
            val_opt_u64(turn.first_response_at_ms)?,
            val_opt_u64(turn.ended_at_ms)?,
            val_opt_u64(turn.activity_at)?,
            turso::Value::Text(turn.token_coverage.as_str().to_owned()),
            turso::Value::Integer(i64::from(turn.token_coverage.is_measured())),
            turso::Value::Text(turn.usd_coverage.as_str().to_owned()),
            turso::Value::Integer(i64::from(turn.usd_coverage.is_measured())),
            val_opt_u64(tok(total.input))?,
            val_opt_u64(tok(total.output))?,
            val_opt_u64(tok(total.read))?,
            val_opt_u64(tok(total.w5m))?,
            val_opt_u64(tok(total.w1h))?,
            val_opt_u64(tok(total.total()))?,
            val_opt_u64(tok(turn.main.tokens.input))?,
            val_opt_u64(tok(turn.main.tokens.output))?,
            val_opt_u64(tok(turn.main.tokens.read))?,
            val_opt_u64(tok(turn.main.tokens.w5m))?,
            val_opt_u64(tok(turn.main.tokens.w1h))?,
            val_opt_u64(tok(turn.sub.tokens.input))?,
            val_opt_u64(tok(turn.sub.tokens.output))?,
            val_opt_u64(tok(turn.sub.tokens.read))?,
            val_opt_u64(tok(turn.sub.tokens.w5m))?,
            val_opt_u64(tok(turn.sub.tokens.w1h))?,
            val_opt_f64(turn.cost()),
            val_opt_f64(turn.main.cost),
            val_opt_f64(turn.sub.cost),
            val_opt_f64(turn.saved()),
            turso::Value::Integer(i64::try_from(turn.requests.len())?),
            turso::Value::Integer(i64::try_from(turn.main_request_count())?),
            turso::Value::Integer(i64::try_from(turn.sub_request_count())?),
            turso::Value::Integer(i64::try_from(turn.tool_call_count)?),
        ];
        next_rows.push(params);
    }
    let existing_rows = read_turns_rows(c, thread_id).await?;
    if existing_rows == next_rows {
        return Ok(false);
    }
    c.execute("DELETE FROM turns WHERE thread_id=?", [thread_id]).await?;
    if !next_rows.is_empty() {
        let mut insert = c
            .prepare(
                "INSERT INTO turns VALUES (\
                 ?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            )
            .await?;
        for params in next_rows {
            insert.execute(params).await?;
        }
    }
    Ok(true)
}

fn val_opt_u64(v: Option<u64>) -> Result<turso::Value> {
    Ok(match v {
        Some(n) => turso::Value::Integer(i64::try_from(n)?),
        None => turso::Value::Null,
    })
}

fn val_opt_str(v: Option<&str>) -> turso::Value {
    match v {
        Some(s) => turso::Value::Text(s.to_owned()),
        None => turso::Value::Null,
    }
}

fn val_opt_f64(v: Option<f64>) -> turso::Value {
    match v.filter(|f| f.is_finite()) {
        Some(f) => turso::Value::Real(f),
        None => turso::Value::Null,
    }
}

fn reconcile_input_with_parsed(
    thread_id: &str,
    metadata: &Value,
    users: Vec<crate::turn_usage::UserInput>,
    tool_calls: Vec<crate::turn_usage::ToolCallInput>,
    turn_ends: Vec<crate::turn_usage::TurnEndInput>,
) -> crate::turn_usage::ReconcileInput {
    let default_provider = metadata
        .get("provider")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("hal.claude")
        .to_owned();
    let requests = parse_requests(metadata);
    let summaries = parse_summaries(metadata);
    let turn_meta = parse_turn_meta(metadata);
    let prices = parse_and_resolve_prices(metadata, &default_provider, &requests, &summaries);
    crate::turn_usage::ReconcileInput {
        thread_id: thread_id.to_owned(),
        default_provider,
        thread_running: false,
        requests,
        summaries,
        turn_ends,
        turn_meta,
        users,
        tool_calls,
        prices,
    }
}

fn reconcile_input_from_rows(
    thread_id: &str,
    metadata: &Value,
    items: &[TurnItemRow],
) -> crate::turn_usage::ReconcileInput {
    let forked_from_item = metadata.get("forked_from_item").and_then(Value::as_u64);
    let (users, tool_calls, turn_ends) = parse_turn_item_rows(items, forked_from_item);
    reconcile_input_with_parsed(thread_id, metadata, users, tool_calls, turn_ends)
}

#[cfg(test)]
pub(crate) fn reconcile_input(
    thread_id: &str,
    metadata: &Value,
    items: &[Value],
) -> crate::turn_usage::ReconcileInput {
    let forked_from_item = metadata.get("forked_from_item").and_then(Value::as_u64);
    let (users, tool_calls, turn_ends) = parse_items(items, forked_from_item);
    reconcile_input_with_parsed(thread_id, metadata, users, tool_calls, turn_ends)
}

fn parse_and_resolve_prices(
    metadata: &Value,
    default_provider: &str,
    requests: &[crate::turn_usage::RequestInput],
    summaries: &[crate::turn_usage::TurnSummaryInput],
) -> Vec<crate::turn_usage::ModelPriceEntry> {
    let rate = |val: &Value| {
        Some(crate::turn_usage::ModelRate {
            input_per_m: val.get("in").and_then(Value::as_f64)?,
            output_per_m: val.get("out").and_then(Value::as_f64)?,
            cache_read_per_m: val.get("read").and_then(Value::as_f64),
            cache_write_5m_per_m: val.get("w5m").and_then(Value::as_f64),
            cache_write_1h_per_m: val.get("w1h").and_then(Value::as_f64),
        })
    };
    let turns: Vec<crate::pricing::TurnPrices<'_>> = metadata
        .get("turns")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|turn| {
            let id = turn.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())?;
            let saved = turn
                .get("model_prices")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(model, val)| Some((model.as_str(), rate(val)?)))
                .collect();
            Some(crate::pricing::TurnPrices {
                id,
                provider: turn.get("provider").and_then(Value::as_str).filter(|s| !s.is_empty()),
                saved,
            })
        })
        .collect();
    let used =
        requests.iter().map(|r| (r.turn_id.as_deref(), r.model.as_str(), Some(r.tokens))).chain(
            summaries.iter().flat_map(|s| {
                s.models.iter().map(|m| (s.turn_id.as_deref(), m.model.as_str(), None))
            }),
        );
    crate::pricing::thread_prices(default_provider, &turns, used)
}

fn parse_tokens(v: &Value) -> crate::turn_usage::Tokens {
    crate::turn_usage::Tokens {
        input: v.get("in").and_then(Value::as_u64).unwrap_or(0),
        output: v.get("out").and_then(Value::as_u64).unwrap_or(0),
        read: v.get("read").and_then(Value::as_u64).unwrap_or(0),
        w5m: v.get("w5m").and_then(Value::as_u64).unwrap_or(0),
        w1h: v.get("w1h").and_then(Value::as_u64).unwrap_or(0),
    }
}

fn parse_requests(metadata: &Value) -> Vec<crate::turn_usage::RequestInput> {
    metadata
        .get("tokens")
        .and_then(|t| t.get("requests"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|r| crate::turn_usage::RequestInput {
                    turn_id: r.get("turn").and_then(Value::as_str).map(str::to_owned),
                    item: r.get("item").and_then(Value::as_u64),
                    at_ms: r.get("at_ms").and_then(Value::as_u64).unwrap_or(0),
                    model: r.get("model").and_then(Value::as_str).unwrap_or_default().to_owned(),
                    subagent: r.get("sub").and_then(Value::as_str).map(str::to_owned),
                    tokens: parse_tokens(r),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_summaries(metadata: &Value) -> Vec<crate::turn_usage::TurnSummaryInput> {
    metadata
        .get("tokens")
        .and_then(|t| t.get("turns"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    let item = t.get("item").and_then(Value::as_u64)?;
                    let at_ms = t.get("at_ms").and_then(Value::as_u64).unwrap_or(0);
                    let turn_id = t.get("turn").and_then(Value::as_str).map(str::to_owned);
                    let models = t
                        .get("models")
                        .and_then(Value::as_array)
                        .map(|ms| {
                            ms.iter()
                                .map(|m| crate::turn_usage::ModelInput {
                                    model: m
                                        .get("model")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_owned(),
                                    tokens: parse_tokens(m),
                                    cost: m.get("cost").and_then(Value::as_f64),
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(crate::turn_usage::TurnSummaryInput { turn_id, item, at_ms, models })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_turn_meta(metadata: &Value) -> Vec<crate::turn_usage::TurnMetaInput> {
    metadata
        .get("turns")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|m| crate::turn_usage::TurnMetaInput {
                    id: m.get("id").and_then(Value::as_str).unwrap_or_default().to_owned(),
                    user_item: m.get("user_item").and_then(Value::as_u64),
                    end_item: m.get("end_item").and_then(Value::as_u64),
                    provider: m.get("provider").and_then(Value::as_str).map(str::to_owned),
                    requested_model: m
                        .get("requested_model")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    resolved_model: m
                        .get("resolved_model")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    effort: m.get("effort").and_then(Value::as_str).map(str::to_owned),
                    submitted_at_ms: m.get("submitted_at_ms").and_then(Value::as_u64),
                    dispatched_at_ms: m.get("dispatched_at_ms").and_then(Value::as_u64),
                    first_response_at_ms: m.get("first_response_at_ms").and_then(Value::as_u64),
                    ended_at_ms: m.get("ended_at_ms").and_then(Value::as_u64),
                    status: m
                        .get("status")
                        .and_then(Value::as_str)
                        .map(crate::turn_usage::TurnStatus::parse)
                        .unwrap_or(crate::turn_usage::TurnStatus::Completed),
                    turn_usage_reported: m
                        .get("turn_usage_reported")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_turn_item_rows(
    items: &[TurnItemRow],
    forked_from_item: Option<u64>,
) -> (
    Vec<crate::turn_usage::UserInput>,
    Vec<crate::turn_usage::ToolCallInput>,
    Vec<crate::turn_usage::TurnEndInput>,
) {
    let mut users = Vec::new();
    let mut tool_calls = Vec::new();
    let mut turn_ends = Vec::new();
    for item in items {
        let Some(id) = item.id else { continue };
        if forked_from_item.is_some_and(|boundary| id <= boundary) {
            continue;
        }
        let at_ms = item.at.map(|s| s.saturating_mul(1000));
        let turn_id = item.turn_id.clone();
        let Some(kind) = &item.kind else { continue };
        if let Some(user) = &kind.user {
            let text = user.text.as_deref().unwrap_or_default();
            if !text.starts_with(HANDBACK) {
                users.push(crate::turn_usage::UserInput { turn_id, item: id, at_ms });
            }
        } else if kind.tool.is_some() {
            tool_calls.push(crate::turn_usage::ToolCallInput { turn_id, item: id });
        } else if let Some(end) = &kind.turn_end {
            let result = end.result.as_ref();
            turn_ends.push(crate::turn_usage::TurnEndInput {
                turn_id,
                item: id,
                at_ms,
                cost: end.turn_cost,
                output_tokens: result.and_then(|r| r.output_tokens),
                is_error: result.and_then(|r| r.is_error).unwrap_or(false),
                subtype: result.and_then(|r| r.subtype.clone()).unwrap_or_default(),
            });
        }
    }
    (users, tool_calls, turn_ends)
}

#[cfg(test)]
fn parse_items(
    items: &[Value],
    forked_from_item: Option<u64>,
) -> (
    Vec<crate::turn_usage::UserInput>,
    Vec<crate::turn_usage::ToolCallInput>,
    Vec<crate::turn_usage::TurnEndInput>,
) {
    let mut users = Vec::new();
    let mut tool_calls = Vec::new();
    let mut turn_ends = Vec::new();
    for item in items {
        let Some(id) = item.get("id").and_then(Value::as_u64) else {
            continue;
        };
        if forked_from_item.is_some_and(|boundary| id <= boundary) {
            continue;
        }
        let at_ms = item.get("at").and_then(Value::as_u64).map(|s| s.saturating_mul(1000));
        let turn_id = item.get("turn_id").and_then(Value::as_str).map(str::to_owned);
        let Some(kind) = item.get("kind").and_then(Value::as_object) else {
            continue;
        };
        if let Some(user) = kind.get("User") {
            let text = user.get("text").and_then(Value::as_str).unwrap_or_default();
            if !text.starts_with(HANDBACK) {
                users.push(crate::turn_usage::UserInput { turn_id, item: id, at_ms });
            }
        } else if kind.contains_key("Tool") {
            tool_calls.push(crate::turn_usage::ToolCallInput { turn_id, item: id });
        } else if let Some(end) = kind.get("TurnEnd") {
            let result = end.get("result");
            turn_ends.push(crate::turn_usage::TurnEndInput {
                turn_id,
                item: id,
                at_ms,
                cost: end.get("turn_cost").and_then(Value::as_f64),
                output_tokens: result.and_then(|r| r.get("output_tokens")).and_then(Value::as_u64),
                is_error: result
                    .and_then(|r| r.get("is_error"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                subtype: result
                    .and_then(|r| r.get("subtype"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            });
        }
    }
    (users, tool_calls, turn_ends)
}

/// Re-reconcile threads with `missing_price` or `estimated` turns whenever the
/// active pricing catalog fingerprint advances. Runs off the UI thread.
pub fn backfill_pricing() -> Result<usize> {
    let db = database()?;
    let fp = crate::pricing::fingerprint();
    let mut cache = write_lock();
    block_on(cache.run(db, async |conn| backfill_pricing_on(conn, &fp).await))
}

#[cfg(test)]
pub(super) async fn backfill_pricing_in(db: &Database, fingerprint: &str) -> Result<usize> {
    let mut c = writer(db).await?;
    backfill_pricing_on(&mut c, fingerprint).await
}

async fn backfill_pricing_on(c: &mut Connection, fingerprint: &str) -> Result<usize> {
    let stored: Option<String> = {
        let mut rows =
            c.query("SELECT value FROM settings WHERE key='pricing_fingerprint'", ()).await?;
        let next = rows.next().await?;
        match next {
            Some(row) => Some(row.get::<String>(0)?),
            None => None,
        }
    };
    if stored.as_deref() == Some(fingerprint) {
        return Ok(0);
    }
    let tx = c.transaction().await?;
    let mut ids = Vec::new();
    let mut rows = tx
        .query(
            "SELECT DISTINCT thread_id FROM turns \
             WHERE usd_coverage IN ('missing_price', 'estimated', 'incomplete') \
                OR (tokens_measured = 1 AND cost_usd IS NULL)",
            (),
        )
        .await?;
    loop {
        let next = rows.next().await?;
        let Some(row) = next else { break };
        ids.push(row.get::<String>(0)?);
    }
    drop(rows);
    let mut updated = 0;
    for id in &ids {
        if let Some(meta) = read_metadata(&tx, id).await? {
            let items = read_turn_items(&tx, id).await?;
            if sync_turns_rows(&tx, id, &meta, &items).await? {
                updated += 1;
            }
        }
    }
    tx.execute(
        "INSERT INTO settings(key,value) VALUES ('pricing_fingerprint',?1) \
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [fingerprint],
    )
    .await?;
    tx.commit().await?;
    if updated > 0 {
        bump_turns_revision();
    }
    Ok(updated)
}

/// Extract sorted `(thread_id, project, archived)` rows read by `thread_stats`
/// from an `index` JSON string. Returns `None` if unparseable or non-object so
/// callers conservatively treat it as changed.
fn index_membership(json: &str) -> Option<Vec<(String, Option<String>, bool)>> {
    let val: Value = serde_json::from_str(json).ok()?;
    if !val.is_object() {
        return None;
    }
    let mut rows = Vec::new();
    if let Some(projects) = val.get("projects").and_then(Value::as_array) {
        for project in projects {
            let path = project.get("path").and_then(Value::as_str).map(str::to_owned);
            if let Some(threads) = project.get("threads").and_then(Value::as_array) {
                for tid in threads {
                    if let Some(id) = tid.as_str() {
                        rows.push((id.to_owned(), path.clone(), false));
                    }
                }
            }
        }
    }
    if let Some(archived) = val.get("archived").and_then(Value::as_array) {
        for entry in archived {
            if let Some(id) = entry.get("id").and_then(Value::as_str) {
                let project = entry.get("project").and_then(Value::as_str).map(str::to_owned);
                rows.push((id.to_owned(), project, true));
            }
        }
    }
    rows.sort_unstable();
    Some(rows)
}

/// Thread IDs whose `(thread_id, project, archived)` membership differs
/// between two sorted [`index_membership`] slices.
fn changed_membership_threads<'a>(
    old: &'a [(String, Option<String>, bool)],
    new: &'a [(String, Option<String>, bool)],
) -> Vec<&'a str> {
    let mut ids = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < old.len() && j < new.len() {
        match old[i].cmp(&new[j]) {
            std::cmp::Ordering::Equal => {
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Less => {
                ids.push(old[i].0.as_str());
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                ids.push(new[j].0.as_str());
                j += 1;
            }
        }
    }
    ids.extend(old[i..].iter().map(|r| r.0.as_str()));
    ids.extend(new[j..].iter().map(|r| r.0.as_str()));
    ids.sort_unstable();
    ids.dedup();
    ids
}

async fn commit_on(
    c: &mut Connection,
    writes: &[&ThreadWrite],
    deleted: &[&str],
    index: Option<&[u8]>,
) -> Result<bool> {
    let tx = c.transaction().await?;
    let mut usage_changed = false;
    for w in writes {
        if put(&tx, w).await? {
            usage_changed = true;
        }
    }
    for id in deleted {
        if !usage_changed && has_turns(&tx, id).await? {
            usage_changed = true;
        }
        tx.execute("DELETE FROM threads WHERE id=?", [*id]).await?;
    }
    if let Some(bytes) = index {
        let next = std::str::from_utf8(bytes)?;
        let prev = if !usage_changed {
            tx.query("SELECT value FROM settings WHERE key='index'", ())
                .await?
                .next()
                .await?
                .map(|row| row.get::<String>(0))
                .transpose()?
        } else {
            None
        };
        let rows_affected = tx
            .execute("UPDATE settings SET value=?1 WHERE key='index' AND value<>?1", [next])
            .await?;
        if !usage_changed && rows_affected > 0 {
            match (prev.as_deref().and_then(index_membership), index_membership(next)) {
                (Some(old), Some(new)) => {
                    for id in changed_membership_threads(&old, &new) {
                        if has_turns(&tx, id).await? {
                            usage_changed = true;
                            break;
                        }
                    }
                }
                _ => usage_changed = true,
            }
        }
    }
    tx.commit().await?;
    Ok(usage_changed)
}

#[cfg(test)]
async fn commit_inner(
    db: &Database,
    writes: &[&ThreadWrite],
    deleted: &[&str],
    index: Option<&[u8]>,
) -> Result<bool> {
    let mut c = writer(db).await?;
    commit_on(&mut c, writes, deleted, index).await
}

pub(super) async fn commit_locked(
    cache: &mut WriterCache,
    db: &Database,
    writes: &[&ThreadWrite],
    deleted: &[&str],
    index: Option<&[u8]>,
) -> Result<()> {
    let changed = if is_global_db(db) {
        cache.run(db, async |conn| commit_on(conn, writes, deleted, index).await).await?
    } else {
        let mut c = writer(db).await?;
        commit_on(&mut c, writes, deleted, index).await?
    };
    if changed {
        bump_turns_revision();
    }
    Ok(())
}

#[cfg(test)]
pub(super) async fn commit(
    db: &Database,
    writes: &[&ThreadWrite],
    deleted: &[&str],
    index: Option<&[u8]>,
) -> Result<()> {
    let mut c = writer(db).await?;
    if commit_on(&mut c, writes, deleted, index).await? {
        bump_turns_revision();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A transcript's tail: its last items, oldest first; all of a shorter one.
    #[test]
    fn a_tail_is_the_last_items_in_order() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let notice = |id: u64| json!({"id": id, "kind": {"Notice": {"text": "n", "error": false}}});
        let doc = json!({"id":"t","cwd":"/test","mode":"Ask","total_cost":0.0,"created_at":1,
            "updated_at":2,"items":[notice(1), notice(2), notice(3)]});
        let reader = reader_for_test(&dir, &doc);
        let ids = |items: Vec<crate::thread::Item>| items.iter().map(|i| i.id).collect::<Vec<_>>();
        assert_eq!(ids(reader.tail(2).unwrap()), [2, 3]);
        assert_eq!(ids(reader.tail(10).unwrap()), [1, 2, 3]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Two writes at once: the second waits for the first to commit, instead
    /// of failing with "database is locked", and keeps what it read.
    #[test]
    fn a_write_waits_for_another_to_finish() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let (db, _, _) = block_on(open(&dir)).unwrap();
        let mut first = block_on(writer(&db)).unwrap();
        let tx = block_on(first.transaction()).unwrap();
        block_on(tx.execute("INSERT INTO settings VALUES ('first','1')", ())).unwrap();
        let second = std::thread::spawn({
            move || {
                block_on(async {
                    let mut c = writer(&db).await?;
                    let tx = c.transaction().await?;
                    // A read first: a deferred transaction would now hold a
                    // snapshot from before the other write commits.
                    let mut rows = tx.query("SELECT count(*) FROM settings", ()).await?;
                    let before: i64 = rows.next().await?.context("no count")?.get(0)?;
                    drop(rows);
                    tx.execute("INSERT INTO settings VALUES ('second','1')", ()).await?;
                    tx.commit().await?;
                    anyhow::Ok((before, std::time::Instant::now()))
                })
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        // Before the commit: the second write can't finish before it starts.
        let first_commit = std::time::Instant::now();
        block_on(tx.commit()).unwrap();
        let (before, second_done) = second.join().unwrap().unwrap();
        assert!(second_done >= first_commit, "the second write waited for the first");
        let mut rows = block_on(
            first.query("SELECT count(*) FROM settings WHERE key IN ('first','second')", ()),
        )
        .unwrap();
        let both: i64 = block_on(rows.next()).unwrap().unwrap().get(0).unwrap();
        assert_eq!(both, 2);
        // It began after the first write committed, so it saw that row.
        let mut rows = block_on(first.query("SELECT count(*) FROM settings", ())).unwrap();
        let after: i64 = block_on(rows.next()).unwrap().unwrap().get(0).unwrap();
        assert_eq!(before, after - 1);
        drop(rows);
        fs::remove_dir_all(&dir).ok();
    }

    /// A thread saved before the read cursor, restored with its history
    /// deferred, is all read once the history comes in; one saved with a
    /// cursor keeps it.
    #[test]
    fn a_deferred_thread_from_before_the_cursor_is_all_read() {
        use crate::thread::{ALL_READ, Thread};
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let (db, _, _) = block_on(open(&dir)).unwrap();
        let items = json!([{"id":0,"kind":{"Notice":{"text":"a","error":false}}},
                           {"id":1,"kind":{"Notice":{"text":"b","error":false}}}]);
        for (id, cursor) in [("old", None), ("new", Some(1))] {
            let mut doc = json!({"id":id,"cwd":"/test","mode":"Ask","total_cost":0.0,
                "created_at":1,"updated_at":2,"items":items});
            if let Some(cursor) = cursor {
                doc["unread_from"] = json!(cursor);
            }
            let write = ThreadWrite::new(id.into(), serde_json::to_vec(&doc).unwrap());
            block_on(commit(&db, &[&write], &[], None)).unwrap();
        }
        let restore = |id: &str| {
            let reader = ThreadReader { id: id.into(), db: db.clone() };
            Thread::restore(reader, false).unwrap().unwrap()
        };
        let mut old = restore("old");
        assert_eq!(old.unread_from(), ALL_READ, "unknown until the history is in");
        old.prepare_history().unwrap();
        assert_eq!(old.unread_from(), 2);
        let mut new = restore("new");
        assert_eq!(new.unread_from(), 1);
        new.prepare_history().unwrap();
        assert_eq!(new.unread_from(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cold_metadata_saves_survive_a_failed_read_and_preserve_the_stored_suffix() {
        use crate::thread::{ItemKind, Thread};

        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let (db, _, _) = block_on(open(&dir)).unwrap();
        let doc = json!({"id":"a","cwd":"/test","mode":"Ask","total_cost":0.0,"created_at":1,"updated_at":2,
            "items":[{"id":2,"kind":{"Notice":{"text":"first","error":false}},"unknown":42},
                     {"id":7,"kind":{"Assistant":{"text":"unfinished","streaming":true}}}]});
        let write = ThreadWrite::new("a".into(), serde_json::to_vec(&doc).unwrap());
        block_on(commit(&db, &[&write], &[], None)).unwrap();

        // A bad payload must not prevent listing the thread, reading its
        // keys or saving a rename. Exercise both ordinary and retry/quit writes.
        let c = db.connect().unwrap();
        let replace_tail = |payload: &str| {
            block_on(c.execute(
                "UPDATE items SET payload=? WHERE thread_id='a' AND position=1",
                [payload],
            ))
            .unwrap();
        };
        replace_tail("bad payload");
        let reader = ThreadReader { id: "a".into(), db: db.clone() };
        let mut t = Thread::restore(reader, false).unwrap().unwrap();
        assert_eq!(t.item_count(), 2);
        assert!(!t.is_untouched());
        assert_eq!(t.item_ids().unwrap().collect::<Vec<_>>(), [2, 7]);
        t.title = Some("renamed".into());
        for full in [false, true] {
            assert!(t.prepare_history().is_err());
            t.mark_persist_dirty();
            let write = t.encode_changes(full).unwrap();
            assert_eq!(write.from, None);
            block_on(commit(&db, &[&write], &[], None)).unwrap();
        }
        let mut rows =
            block_on(c.query("SELECT payload FROM items WHERE thread_id='a' AND position=1", ()))
                .unwrap();
        assert_eq!(
            block_on(rows.next()).unwrap().unwrap().get::<String>(0).unwrap(),
            "bad payload"
        );
        drop(rows);

        // The next read retries. A cold start settles the interrupted stream.
        // The repaired suffix is saved from its position, preserving the
        // untouched prefix byte-for-byte (including unknown fields).
        replace_tail(&doc["items"][1].to_string());
        assert!(matches!(t.item(7).unwrap().kind, ItemKind::Assistant { streaming: false, .. }));
        t.prepare_history().unwrap();
        assert_eq!(t.item_ids().unwrap().collect::<Vec<_>>(), [2, 7]);
        let write = t.encode_changes(false).unwrap();
        // The previous full retry only updated metadata. No item replacement
        // was outstanding when the body was loaded.
        assert_eq!(write.from, Some(1));
        block_on(commit(&db, &[&write], &[], None)).unwrap();
        let restored = block_on(read_document(&c, "a")).unwrap().unwrap();
        assert_eq!(restored["title"], "renamed");
        assert_eq!(restored["items"][0], doc["items"][0]);
        assert_eq!(restored["items"][1]["kind"]["Assistant"]["streaming"], false);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cold_restore_persists_interrupted_turn_usage_without_replacing_items() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let (db, _, _) = block_on(open(&dir)).unwrap();
        let doc = json!({"id":"a","cwd":"/test","mode":"Ask","total_cost":0.0,"created_at":1,"updated_at":2,
            "turns":[{"id":"t","user_item":1,"status":"running"}],
            "items":[{"id":1,"turn_id":"t","kind":{"User":{"text":"hello"}},"unknown":42}]});
        let write = ThreadWrite::new("a".into(), serde_json::to_vec(&doc).unwrap());
        block_on(commit(&db, &[&write], &[], None)).unwrap();
        let reader = ThreadReader { id: "a".into(), db: db.clone() };
        let mut thread = crate::thread::Thread::restore(reader, false).unwrap().unwrap();
        assert!(thread.take_persist_dirty());
        let write = thread.encode_changes(false).unwrap();
        assert_eq!(write.from, None);
        block_on(commit(&db, &[&write], &[], None)).unwrap();
        let c = db.connect().unwrap();
        let mut rows =
            block_on(c.query("SELECT status FROM turns WHERE thread_id='a' AND turn_id='t'", ()))
                .unwrap();
        assert_eq!(
            block_on(rows.next()).unwrap().unwrap().get::<String>(0).unwrap(),
            "interrupted"
        );
        drop(rows);
        let saved = block_on(read_document(&c, "a")).unwrap().unwrap();
        assert_eq!(saved["items"], doc["items"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn background_hydration_cannot_replace_an_intervening_item_edit() {
        use crate::thread::{ItemKind, Thread};
        use gpui::AppContext as _;

        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let (db, _, _) = block_on(open(&dir)).unwrap();
        let doc = json!({"id":"a","cwd":"/test","mode":"Ask","total_cost":0.0,"created_at":1,"updated_at":2,
            "items":[{"id":17,"kind":{"Thinking":{"text":"work","expanded":false,"streaming":true}}}]});
        let write = ThreadWrite::new("a".into(), serde_json::to_vec(&doc).unwrap());
        block_on(commit(&db, &[&write], &[], None)).unwrap();
        let reader = ThreadReader { id: "a".into(), db };
        // The same record in a restart handoff keeps its live stream slots.
        let handed_over = Thread::restore(reader.clone(), true).unwrap().unwrap();
        assert!(matches!(
            handed_over.item(17).unwrap().kind,
            ItemKind::Thinking { streaming: true, .. }
        ));
        let app = gpui::TestAppContext::single();
        let (thread, load) = app.update(|cx| {
            let thread = cx.new(|_| Thread::restore(reader, false).unwrap().unwrap());
            let load = thread.update(cx, |t, cx| {
                let load = t.load_history(cx).unwrap();
                t.toggle_expanded(0, cx);
                load
            });
            (thread, load)
        });
        app.run_until_parked();
        block_on(load).unwrap();
        app.read(|cx| {
            assert!(matches!(
                thread.read(cx).item(17).unwrap().kind,
                ItemKind::Thinking { expanded: true, streaming: false, .. }
            ));
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn importing_retries_atomically_and_preserves_unlisted_documents() {
        block_on(async {
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            let legacy = dir.join("threads");
            fs::create_dir_all(&legacy).unwrap();
            let idx = json!({"projects":[{"path":"/test","threads":["a"]}],"active_thread":"a","archived":[]});
            fs::write(dir.join("index.json"), idx.to_string()).unwrap();
            let item =
                json!({"id":1,"kind":{"Notice":{"text":"hello","error":false}},"unknown":42});
            let mut doc = json!({"id":"a","cwd":"/test","title":"Title","model":null,"mode":"Ask","total_cost":0.1,"created_at":1,"updated_at":2,"items":[item],"future_field":"keep"});
            fs::write(legacy.join("a.json"), doc.to_string()).unwrap();
            fs::write(legacy.join("b.json"), "{").unwrap();
            assert!(open(&dir).await.is_err());
            doc["id"] = json!("b");
            fs::write(legacy.join("b.json"), doc.to_string()).unwrap();
            let (db, _, fresh) = open(&dir).await.unwrap();
            assert!(!fresh);
            let c = db.connect().unwrap();
            assert_eq!(read_document(&c, "b").await.unwrap(), Some(doc.clone()));
            let mut patch = doc.clone();
            patch["title"] = json!("changed");
            patch["items"] = json!([{"id":2,"kind":{"Notice":{"text":"next","error":false}}}]);
            let mut write = ThreadWrite::new("b".into(), serde_json::to_vec(&patch).unwrap());
            write.from = Some(1);
            commit(&db, &[&write], &[], None).await.unwrap();
            let after = read_document(&c, "b").await.unwrap().unwrap();
            assert_eq!(after["items"][0], doc["items"][0]);
            assert_eq!(after["items"][1], patch["items"][0]);
            // A late save must never resurrect an already deleted thread.
            let mut older = super::super::SaveBatch::start();
            older.threads.push(ThreadWrite::new(
                "a".into(),
                serde_json::to_vec(&{
                    let mut a = doc.clone();
                    a["id"] = json!("a");
                    a
                })
                .unwrap(),
            ));
            let mut newer = super::super::SaveBatch::start();
            newer.deleted.push("a".into());
            std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        newer.write_to(Ok(&db), &dir).unwrap();
                        older.write_to(Ok(&db), &dir).unwrap();
                    })
                    .join()
                    .unwrap();
            });
            assert!(read_document(&c, "a").await.unwrap().is_none());
            let bad = ThreadWrite::new("broken".into(), vec![]);
            assert!(
                commit(
                    &db,
                    &[&ThreadWrite::new("b".into(), serde_json::to_vec(&doc).unwrap()), &bad],
                    &[],
                    None
                )
                .await
                .is_err()
            );
            assert_eq!(read_document(&c, "b").await.unwrap(), Some(after));
            commit(&db, &[], &["b"], None).await.unwrap();
            assert!(read_document(&c, "b").await.unwrap().is_none());
            let mut rows =
                c.query("SELECT count(*) FROM items WHERE thread_id='b'", ()).await.unwrap();
            assert_eq!(rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(), 0);
            drop(rows);
            drop(c);
            drop(db);
            let (db, _, _) = open(&dir).await.unwrap();
            assert!(read_document(&db.connect().unwrap(), "b").await.unwrap().is_none());
            assert_eq!(fs::read_to_string(legacy.join("b.json")).unwrap(), doc.to_string());
            drop(db);
            fs::remove_dir_all(dir).unwrap();
        });
    }

    #[test]
    fn required_feature_is_refused_after_reopening_the_store() {
        // Accounts this build understands: a store marked with them opens.
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        block_on(async {
            let (db, _, _) = open(&dir).await.unwrap();
            record_requirement(&db, REQUIRES_ACCOUNTS).await.unwrap();
            drop(db);
            let (_, _, fresh) = open(&dir).await.expect("a store requiring accounts opens");
            assert!(!fresh);
        });
        fs::remove_dir_all(dir).unwrap();
        let key = "requires:future-feature";
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        block_on(async {
            let (db, _, fresh) = open(&dir).await.unwrap();
            assert!(fresh);
            drop(db);

            let (db, _, fresh) = open(&dir).await.unwrap();
            assert!(!fresh, "an existing unmarked database still opens");
            record_requirement(&db, key).await.unwrap();
            record_requirement(&db, key).await.unwrap();
            drop(db);

            let err = open(&dir).await.err().expect("marked database opened");
            assert!(err.to_string().contains("This data needs a newer Halicarnassus"));
            assert!(err.to_string().contains(key.strip_prefix("requires:").unwrap()));
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn migrates_v1_database_to_v2_and_syncs_turns_on_incremental_writes() {
        block_on(async {
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join(NAME);
            // Seed a v1 database (without the turns table).
            let v1 = Builder::new_local(path.to_str().unwrap()).build().await.unwrap();
            let c = v1.connect().unwrap();
            c.execute_batch(
                "CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE threads(id TEXT PRIMARY KEY, metadata TEXT NOT NULL);
                 CREATE TABLE items(thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
                   position INTEGER NOT NULL, item_id INTEGER NOT NULL, payload TEXT NOT NULL,
                   PRIMARY KEY(thread_id,position), UNIQUE(thread_id,item_id));
                 PRAGMA user_version=1;",
            )
            .await
            .unwrap();
            c.execute(
                "INSERT INTO settings VALUES ('index', ?)",
                [json!({"projects":[{"path":"/p","threads":["t1"]}],"archived":[]}).to_string()],
            )
            .await
            .unwrap();
            let meta = json!({
                "id": "t1", "cwd": "/p", "provider": "hal.codex", "mode": "Auto",
                "total_cost": 0.0, "created_at": 1000, "updated_at": 1010,
                "tokens": {"requests": [{"at_ms": 1005000, "model": "gpt-6", "in": 50, "out": 20, "read": 400}], "turns": []},
                "items": []
            });
            c.execute("INSERT INTO threads VALUES ('t1', ?)", [meta.to_string()]).await.unwrap();
            let end = json!({"id": 2, "at": 1010, "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success"}, "turn_cost": null}}});
            c.execute("INSERT INTO items VALUES ('t1', 0, 2, ?)", [end.to_string()]).await.unwrap();
            drop(c);
            drop(v1);

            // Opening migrates v1 -> v2 and backfills turns.
            let (db, _, fresh) = open(&dir).await.unwrap();
            assert!(!fresh);
            let c = db.connect().unwrap();
            let ver: i64 = c
                .query("PRAGMA user_version", ())
                .await
                .unwrap()
                .next()
                .await
                .unwrap()
                .unwrap()
                .get(0)
                .unwrap();
            assert_eq!(ver, 2);
            let mut rows = c
                .query("SELECT provider, token_coverage, usd_coverage, total_tokens FROM turns WHERE thread_id='t1'", ())
                .await
                .unwrap();
            let row = rows.next().await.unwrap().unwrap();
            assert_eq!(row.get::<String>(0).unwrap(), "hal.codex");
            assert_eq!(row.get::<String>(1).unwrap(), "derived");
            assert_eq!(row.get::<String>(2).unwrap(), "missing_price");
            assert_eq!(row.get::<i64>(3).unwrap(), 470);
            drop(rows);

            // Incremental streaming write (assistant delta only) keeps turns intact, then TurnEnd adds turn 2.
            let mut patch = meta.clone();
            patch["items"] = json!([{"id": 3, "at": 1020, "kind": {"Assistant": {"text": "stream", "streaming": true}}}]);
            let mut w1 = ThreadWrite::new("t1".into(), serde_json::to_vec(&patch).unwrap());
            w1.from = Some(1);
            commit(&db, &[&w1], &[], None).await.unwrap();
            let count: i64 = c
                .query("SELECT count(*) FROM turns WHERE thread_id='t1'", ())
                .await
                .unwrap()
                .next()
                .await
                .unwrap()
                .unwrap()
                .get(0)
                .unwrap();
            assert_eq!(count, 1);

            let mut patch2 = meta.clone();
            patch2["items"] = json!([{"id": 4, "at": 1030, "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success"}, "turn_cost": null}}}]);
            let mut w2 = ThreadWrite::new("t1".into(), serde_json::to_vec(&patch2).unwrap());
            w2.from = Some(2);
            commit(&db, &[&w2], &[], None).await.unwrap();
            let count2: i64 = c
                .query("SELECT count(*) FROM turns WHERE thread_id='t1'", ())
                .await
                .unwrap()
                .next()
                .await
                .unwrap()
                .unwrap()
                .get(0)
                .unwrap();
            assert_eq!(count2, 2);

            drop(c);
            drop(db);
            fs::remove_dir_all(dir).unwrap();
        });
    }

    /// `provider` prices `model` at $1 in, $4 out per million tokens.
    fn announce_price(provider: &str, model: &str) {
        crate::pricing::announce(
            provider,
            crate::pricing::Table {
                prices: vec![crate::agent::protocol::ModelPrice {
                    model: model.into(),
                    rate: crate::agent::protocol::Rate {
                        input_per_m: 1.0,
                        output_per_m: 4.0,
                        ..Default::default()
                    },
                    variants: Vec::new(),
                }],
                models_dev: Vec::new(),
            },
        );
    }

    fn user(id: u64, turn: Option<&str>) -> Value {
        json!({"id": id, "at": 1_000 + id, "turn_id": turn, "kind": {"User": {"text": "go"}}})
    }

    fn end(id: u64, turn: Option<&str>, cost: Option<f64>) -> Value {
        json!({"id": id, "at": 1_000 + id, "turn_id": turn,
               "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success"}, "turn_cost": cost}}})
    }

    #[test]
    fn an_import_keeps_native_and_unknown_costs_and_prices_the_next_measured_turn() {
        const PROVIDER: &str = "test.import-priced";
        announce_price(PROVIDER, "m-1");
        // Two imported turns (no turn records): one the provider reported a
        // cost for, one with none. Then a measured turn run in the app.
        let meta = json!({
            "id": "imp", "provider": PROVIDER,
            "tokens": {
                "requests": [{"turn": "t3", "at_ms": 1_006_000u64, "model": "m-1", "in": 1_000_000, "out": 0}],
                "turns": []
            },
            "turns": [{"id": "t3", "provider": PROVIDER, "user_item": 5, "end_item": 6, "status": "completed"}]
        });
        let items = [
            user(1, None),
            end(2, None, Some(0.5)),
            user(3, None),
            end(4, None, None),
            user(5, Some("t3")),
            end(6, Some("t3"), None),
        ];
        let input = reconcile_input("imp", &meta, &items);
        let turns = crate::turn_usage::reconcile(&input).turns;
        assert_eq!(turns.len(), 3, "{turns:?}");
        // The reported cost stays as it was, not an estimate.
        assert_eq!(turns[0].cost(), Some(0.5));
        assert!(!turns[0].is_estimated_usd());
        // Unknown and no usage: no cost, never a made-up one.
        assert_eq!(turns[1].cost(), None);
        // The measured turn is priced from its provider's announced rate.
        assert_eq!(turns[2].turn_id, "t3");
        assert!((turns[2].cost().unwrap() - 1.0).abs() < 1e-9, "{:?}", turns[2].cost());
        assert!(turns[2].is_estimated_usd());
    }

    #[test]
    fn a_summary_only_turn_is_priced_through_the_shared_helper() {
        // Antigravity reports a turn summary and no per-request usage; its ids
        // carry an effort level.
        const PROVIDER: &str = "test.agy-summary";
        announce_price(PROVIDER, "gemini-x-flash");
        let meta = json!({
            "id": "agy", "provider": PROVIDER,
            "tokens": {
                "requests": [],
                "turns": [{"turn": "a1", "item": 2, "at_ms": 1_002_000u64,
                           "models": [{"model": "gemini-x-flash-low", "in": 1_000_000, "out": 250_000}]}]
            },
            "turns": [{"id": "a1", "provider": PROVIDER, "user_item": 1, "end_item": 2, "status": "completed"}]
        });
        let items = [user(1, Some("a1")), end(2, Some("a1"), None)];
        let input = reconcile_input("agy", &meta, &items);
        assert_eq!(input.prices.len(), 1, "{:?}", input.prices);
        assert_eq!(input.prices[0].turn_id.as_deref(), Some("a1"));
        assert_eq!(input.prices[0].model, "gemini-x-flash-low");
        let turns = crate::turn_usage::reconcile(&input).turns;
        assert_eq!(turns.len(), 1, "{turns:?}");
        // 1M in at $1 + 0.25M out at $4.
        assert!((turns[0].cost().unwrap() - 2.0).abs() < 1e-9, "{:?}", turns[0].cost());
        assert!(turns[0].is_estimated_usd());
    }

    #[test]
    fn backfill_pricing_updates_missing_price_turns_and_skips_when_fingerprint_matches() {
        // A provider id of its own: the price tables are process-wide.
        crate::pricing::announce(
            "test.codex-backfill",
            crate::pricing::Table {
                prices: vec![crate::agent::protocol::ModelPrice {
                    model: "gpt-5.3-codex".into(),
                    rate: crate::agent::protocol::Rate {
                        input_per_m: 1.75,
                        output_per_m: 14.0,
                        cache_read_per_m: Some(0.175),
                        ..Default::default()
                    },
                    variants: Vec::new(),
                }],
                models_dev: Vec::new(),
            },
        );
        block_on(async {
            let db = Builder::new_local(":memory:").build().await.unwrap();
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
            c.execute_batch(TURNS_SCHEMA).await.unwrap();
            c.execute(
                "INSERT INTO settings VALUES ('index', ?)",
                [json!({"projects":[{"path":"/p","threads":["tc"]}],"archived":[]}).to_string()],
            )
            .await
            .unwrap();
            // Seed a Codex turn using a model its provider prices (gpt-5.3-codex),
            // initially stored with missing_price in `turns` (as before pricing existed).
            let doc = json!({
                "id": "tc", "cwd": "/p", "provider": "test.codex-backfill", "mode": "Auto",
                "total_cost": 0.0, "created_at": 1_780_000_000u64, "updated_at": 1_780_000_010u64,
                "tokens": {
                    "requests": [{"at_ms": 1_780_000_005_000u64, "model": "gpt-5.3-codex", "in": 1_000_000, "out": 500_000, "read": 1_000_000}],
                    "turns": []
                },
                "items": []
            });
            c.execute("INSERT INTO threads VALUES ('tc', ?)", [doc.to_string()]).await.unwrap();
            let end = json!({"id": 2, "at": 1_780_000_010u64, "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success"}, "turn_cost": null}}});
            c.execute("INSERT INTO items VALUES ('tc', 0, 2, ?)", [end.to_string()]).await.unwrap();
            c.execute(
                "INSERT INTO turns(thread_id, turn_index, turn_id, provider, status, token_coverage, tokens_measured, usd_coverage, usd_measured, request_count, main_request_count, sub_request_count, tool_call_count) \
                 VALUES ('tc', 0, 'legacy:tc:item:2', 'test.codex-backfill', 'completed', 'derived', 1, 'missing_price', 0, 1, 1, 0, 0)",
                (),
            )
            .await
            .unwrap();
            drop(c);

            // First backfill re-reconciles `tc` using the announced price and bumps revision.
            let rev_before = turns_revision();
            let updated = backfill_pricing_in(&db, "fp-1").await.unwrap();
            assert_eq!(updated, 1);
            assert!(turns_revision() > rev_before);

            let c = db.connect().unwrap();
            let row = c
                .query(
                    "SELECT usd_coverage, usd_measured, cost_usd, saved_usd FROM turns WHERE thread_id='tc'",
                    (),
                )
                .await
                .unwrap()
                .next()
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.get::<String>(0).unwrap(), "estimated");
            assert_eq!(row.get::<i64>(1).unwrap(), 1);
            // 1M*1.75 + 1M*0.175 + 0.5M*14.0 = 8.925 USD; saved = 1M*(1.75 - 0.175) = 1.575 USD
            assert!((row.get::<f64>(2).unwrap() - 8.925).abs() < 1e-9);
            assert!((row.get::<f64>(3).unwrap() - 1.575).abs() < 1e-9);
            drop(c);

            // Second call with the same fingerprint is a no-op.
            assert_eq!(backfill_pricing_in(&db, "fp-1").await.unwrap(), 0);
            // Advancing the fingerprint when `tc` still reconciles identically reports 0 updated.
            assert_eq!(backfill_pricing_in(&db, "fp-2").await.unwrap(), 0);
            drop(db);
        });
    }

    #[test]
    fn commit_skips_usage_bump_on_streaming_and_non_usage_edits() {
        block_on(async {
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            let (db, _, _) = open(&dir).await.unwrap();

            let mut t1 = json!({
                "id": "t1", "title": "First", "cwd": "/p", "provider": "hal.claude", "mode": "Auto",
                "total_cost": 0.0, "created_at": 1000, "updated_at": 1005,
                "tokens": {
                    "requests": [{"at_ms": 1_001_000u64, "model": "claude-sonnet-4-6", "in": 100, "out": 50, "read": 0}],
                    "turns": []
                },
                "items": [
                    {"id": 1, "at": 1000, "kind": {"User": {"text": "hi"}}},
                    {"id": 2, "at": 1005, "kind": {"Tool": {"name": "Read", "output": "a"}}}
                ]
            });
            let w_t1 = ThreadWrite::new("t1".into(), serde_json::to_vec(&t1).unwrap());
            let rev_before = turns_revision();
            commit(&db, &[&w_t1], &[], None).await.unwrap();
            assert!(turns_revision() > rev_before);

            // Streaming assistant text + updated_at/context metadata bump does NOT flag usage changed.
            t1["updated_at"] = json!(1006);
            t1["context"] = json!({"used": 150, "window": 200_000});
            let mut stream = t1.clone();
            stream["items"] = json!([
                {"id": 3, "at": 1006, "kind": {"Assistant": {"text": "hel", "streaming": true}}}
            ]);
            let mut w_stream = ThreadWrite::new("t1".into(), serde_json::to_vec(&stream).unwrap());
            w_stream.from = Some(2);
            assert!(!commit_inner(&db, &[&w_stream], &[], None).await.unwrap());

            t1["updated_at"] = json!(1007);
            stream = t1.clone();
            stream["items"] = json!([
                {"id": 3, "at": 1007, "kind": {"Assistant": {"text": "hello world", "streaming": true}}}
            ]);
            let mut w_stream2 = ThreadWrite::new("t1".into(), serde_json::to_vec(&stream).unwrap());
            w_stream2.from = Some(2);
            assert!(!commit_inner(&db, &[&w_stream2], &[], None).await.unwrap());

            // Updating an existing Tool item's output in place does NOT flag usage changed.
            let mut tool_out = t1.clone();
            tool_out["items"] = json!([
                {"id": 2, "at": 1005, "kind": {"Tool": {"name": "Read", "output": "longer output"}}},
                {"id": 3, "at": 1007, "kind": {"Assistant": {"text": "hello world", "streaming": false}}}
            ]);
            let mut w_tool = ThreadWrite::new("t1".into(), serde_json::to_vec(&tool_out).unwrap());
            w_tool.from = Some(1);
            assert!(!commit_inner(&db, &[&w_tool], &[], None).await.unwrap());

            // Truncating an existing Tool item via `from > 0` DOES re-reconcile and flag usage changed.
            let mut trunc = t1.clone();
            trunc["items"] = json!([]);
            let mut w_trunc = ThreadWrite::new("t1".into(), serde_json::to_vec(&trunc).unwrap());
            w_trunc.from = Some(1);
            assert!(commit_inner(&db, &[&w_trunc], &[], None).await.unwrap());

            // Adding a new token request DOES flag usage changed.
            t1["tokens"]["requests"] = json!([
                {"at_ms": 1_001_000u64, "model": "claude-sonnet-4-6", "in": 100, "out": 50, "read": 0},
                {"at_ms": 1_008_000u64, "model": "claude-sonnet-4-6", "in": 200, "out": 80, "read": 100}
            ]);
            let mut meta = t1.clone();
            meta["items"] = json!([]);
            let meta_write = |m: &Value| ThreadWrite {
                id: "t1".into(),
                payload: ThreadPayload::Raw(serde_json::to_vec(m).unwrap()),
                from: None,
                seq: None,
            };
            assert!(commit_inner(&db, &[&meta_write(&meta)], &[], None).await.unwrap());

            // Non-usage metadata edits do NOT flag usage changed; renaming DOES.
            meta["mode"] = json!("Ask");
            meta["updated_at"] = json!(1010);
            assert!(!commit_inner(&db, &[&meta_write(&meta)], &[], None).await.unwrap());
            meta["title"] = json!("Renamed");
            assert!(commit_inner(&db, &[&meta_write(&meta)], &[], None).await.unwrap());

            drop(db);
            fs::remove_dir_all(dir).unwrap();
        });
    }

    #[test]
    fn commit_flags_usage_bump_on_index_membership_and_delete_for_threads_with_turns() {
        block_on(async {
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            let (db, _, _) = open(&dir).await.unwrap();

            // Creating, renaming, and indexing an empty thread (0 turns) does NOT flag usage changed.
            let mut empty = json!({
                "id": "empty", "cwd": "/p", "provider": "hal.claude", "mode": "Auto",
                "total_cost": 0.0, "created_at": 1000, "updated_at": 1000, "items": []
            });
            let w_empty = ThreadWrite::new("empty".into(), serde_json::to_vec(&empty).unwrap());
            let idx1 = json!({
                "projects": [{"path": "/p", "threads": ["empty"]}],
                "active_thread": "empty",
                "archived": []
            });
            let idx_commit = |idx: &Value| serde_json::to_vec(idx).unwrap();
            assert!(!commit_inner(&db, &[&w_empty], &[], Some(&idx_commit(&idx1))).await.unwrap());

            empty["title"] = json!("Still empty");
            let w_empty_rename = ThreadWrite {
                id: "empty".into(),
                payload: ThreadPayload::Raw(serde_json::to_vec(&empty).unwrap()),
                from: None,
                seq: None,
            };
            assert!(!commit_inner(&db, &[&w_empty_rename], &[], None).await.unwrap());

            // Seed a thread with a turn.
            let t1 = json!({
                "id": "t1", "title": "First", "cwd": "/p", "provider": "hal.claude", "mode": "Auto",
                "total_cost": 0.0, "created_at": 1000, "updated_at": 1005,
                "tokens": {
                    "requests": [{"at_ms": 1_001_000u64, "model": "claude-sonnet-4-6", "in": 100, "out": 50, "read": 0}],
                    "turns": []
                },
                "items": [{"id": 1, "at": 1000, "kind": {"User": {"text": "hi"}}}]
            });
            let w_t1 = ThreadWrite::new("t1".into(), serde_json::to_vec(&t1).unwrap());
            assert!(commit_inner(&db, &[&w_t1], &[], None).await.unwrap());

            // Adding `t1` to project `/p` flags usage changed; switching active_thread/last_mode/order
            // does NOT; archiving `t1` DOES.
            let idx2 = json!({
                "projects": [{"path": "/p", "threads": ["empty", "t1"]}],
                "active_thread": "t1",
                "last_mode": "Auto",
                "archived": []
            });
            assert!(commit_inner(&db, &[], &[], Some(&idx_commit(&idx2))).await.unwrap());

            let idx_switch = json!({
                "projects": [{"path": "/p", "threads": ["t1", "empty"]}],
                "active_thread": "empty",
                "last_mode": "Ask",
                "archived": []
            });
            assert!(!commit_inner(&db, &[], &[], Some(&idx_commit(&idx_switch))).await.unwrap());

            let idx_archive = json!({
                "projects": [{"path": "/p", "threads": ["empty"]}],
                "active_thread": "empty",
                "last_mode": "Ask",
                "archived": [{"id": "t1", "project": "/p", "updated_at": 1010, "archived_at": 1011}]
            });
            assert!(commit_inner(&db, &[], &[], Some(&idx_commit(&idx_archive))).await.unwrap());

            // Deleting an empty thread does NOT flag usage changed; moving/unarchiving/malformed
            // index and deleting `t1` DO.
            let idx_unarchive = json!({
                "projects": [{"path": "/q", "threads": ["t1"]}, {"path": "/p", "threads": ["empty"]}],
                "active_thread": "empty",
                "archived": []
            });
            assert!(commit_inner(&db, &[], &[], Some(&idx_commit(&idx_unarchive))).await.unwrap());

            let idx_move = json!({
                "projects": [{"path": "/r", "threads": ["t1"]}, {"path": "/p", "threads": ["empty"]}],
                "active_thread": "empty",
                "archived": []
            });
            assert!(commit_inner(&db, &[], &[], Some(&idx_commit(&idx_move))).await.unwrap());
            assert!(commit_inner(&db, &[], &[], Some(b"[]")).await.unwrap());

            assert!(!commit_inner(&db, &[], &["empty"], None).await.unwrap());
            assert!(commit_inner(&db, &[], &["t1"], None).await.unwrap());

            drop(db);
            fs::remove_dir_all(dir).unwrap();
        });
    }

    #[test]
    fn commit_suffix_writes_detect_title_cwd_overwritten_tool_and_corrupt_suffix() {
        block_on(async {
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            let (db, _, _) = open(&dir).await.unwrap();

            let mut t1 = json!({
                "id": "t1", "title": "Init", "cwd": "/p", "provider": "hal.claude", "mode": "Auto",
                "total_cost": 0.0, "created_at": 1000, "updated_at": 1005,
                "tokens": {
                    "requests": [{"at_ms": 1_001_000u64, "model": "claude-sonnet-4-6", "in": 100, "out": 50, "read": 0}],
                    "turns": []
                },
                "items": [
                    {"id": 1, "at": 1000, "kind": {"User": {"text": "hi"}}},
                    {"id": 2, "at": 1005, "kind": {"Tool": {"name": "Read", "output": "a"}}}
                ]
            });
            let w_init = ThreadWrite::new("t1".into(), serde_json::to_vec(&t1).unwrap());
            assert!(commit_inner(&db, &[&w_init], &[], None).await.unwrap());

            // Overwriting an existing Tool item with an Assistant item triggers resync & changes turns.
            let mut replace_tool = t1.clone();
            replace_tool["items"] = json!([
                {"id": 3, "at": 1006, "kind": {"Assistant": {"text": "replaced", "streaming": false}}}
            ]);
            let mut w_replace =
                ThreadWrite::new("t1".into(), serde_json::to_vec(&replace_tool).unwrap());
            w_replace.from = Some(1);
            assert!(commit_inner(&db, &[&w_replace], &[], None).await.unwrap());

            // Changing title or cwd during a `from > 0` suffix write flags usage changed.
            t1["title"] = json!("Retitled");
            let mut retitle = t1.clone();
            retitle["items"] = json!([
                {"id": 3, "at": 1007, "kind": {"Assistant": {"text": "replaced", "streaming": false}}}
            ]);
            let mut w_retitle =
                ThreadWrite::new("t1".into(), serde_json::to_vec(&retitle).unwrap());
            w_retitle.from = Some(1);
            assert!(commit_inner(&db, &[&w_retitle], &[], None).await.unwrap());

            t1["cwd"] = json!("/p2");
            let mut recwd = t1.clone();
            recwd["items"] = json!([
                {"id": 3, "at": 1008, "kind": {"Assistant": {"text": "replaced", "streaming": false}}}
            ]);
            let mut w_recwd = ThreadWrite::new("t1".into(), serde_json::to_vec(&recwd).unwrap());
            w_recwd.from = Some(1);
            assert!(commit_inner(&db, &[&w_recwd], &[], None).await.unwrap());

            // Overwriting a corrupt suffix payload heals cleanly and conservatively re-reconciles.
            let c = db.connect().unwrap();
            c.execute(
                "UPDATE items SET payload='not-json' WHERE thread_id='t1' AND position=1",
                (),
            )
            .await
            .unwrap();
            drop(c);
            let mut heal = t1.clone();
            heal["items"] = json!([
                {"id": 4, "at": 1009, "kind": {"Assistant": {"text": "healed", "streaming": false}}}
            ]);
            let mut w_heal = ThreadWrite::new("t1".into(), serde_json::to_vec(&heal).unwrap());
            w_heal.from = Some(1);
            assert!(!commit_inner(&db, &[&w_heal], &[], None).await.unwrap());

            drop(db);
            fs::remove_dir_all(dir).unwrap();
        });
    }

    #[test]
    fn open_backfills_archived_parents_from_thread_metadata() {
        block_on(async {
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            let (db, _, _) = open(&dir).await.unwrap();

            let child = json!({
                "id": "child-1",
                "title": "Worker",
                "cwd": "/p",
                "provider": "hal.claude",
                "mode": "Auto",
                "parent": {"thread": "parent-1"},
                "total_cost": 0.0,
                "created_at": 1000,
                "updated_at": 1005,
                "items": []
            });
            let w = ThreadWrite::new("child-1".into(), serde_json::to_vec(&child).unwrap());
            // Legacy archived entry without `parent` field in index JSON.
            let idx = json!({
                "projects": [{"path": "/p", "threads": ["parent-1"]}],
                "active_thread": "parent-1",
                "archived": [{
                    "id": "child-1",
                    "title": "Worker",
                    "project": "/p",
                    "preview": "",
                    "updated_at": 1005,
                    "archived_at": 1010
                }]
            });
            let idx_bytes = serde_json::to_vec(&idx).unwrap();
            commit_inner(&db, &[&w], &[], Some(&idx_bytes)).await.unwrap();
            // Simulate a database saved before the backfill marker existed.
            let c = db.connect().unwrap();
            c.execute("DELETE FROM settings WHERE key=?", [ARCHIVED_PARENTS_BACKFILLED])
                .await
                .unwrap();
            drop(c);
            drop(db);

            let (db2, loaded, _) = open(&dir).await.unwrap();
            assert_eq!(loaded.archived.len(), 1);
            assert_eq!(
                loaded.archived[0].parent,
                Some(crate::thread::ThreadParent::Thread("parent-1".into()))
            );
            drop(db2);

            // A subsequent open skips the backfill (marker recorded) and still
            // sees the persisted parent on the archived entry.
            let (db3, loaded_again, _) = open(&dir).await.unwrap();
            assert_eq!(
                loaded_again.archived[0].parent,
                Some(crate::thread::ThreadParent::Thread("parent-1".into()))
            );
            drop(db3);
            fs::remove_dir_all(dir).unwrap();
        });
    }

    #[test]
    fn sync_turns_slim_matches_value_reconcile() {
        block_on(async {
            let dir = std::env::temp_dir().join(format!("hal-slim-{}", uuid::Uuid::new_v4()));
            let (db, _, _) = open(&dir).await.unwrap();

            let items = vec![
                json!({"id": 1, "at": 1000, "turn_id": "t0", "kind": {"User": {"text": "forked"}}}),
                json!({"id": 2, "at": 1001, "turn_id": "t1", "kind": {"User": {"text": "real question"}}}),
                json!({"id": 3, "at": 1002, "turn_id": "t1", "kind": {"User": {"text": "[Subagent hand-back] done"}}}),
                json!({"id": 4, "at": 1003, "turn_id": "t1", "kind": {"Thinking": {"text": "hmm", "streaming": false, "expanded": false}}}),
                json!({"id": 5, "at": 1004, "turn_id": "t1", "kind": {"Tool": {"id": "tc-1", "name": "Read", "input": {"big": "x".repeat(4096)}, "output": "y".repeat(4096), "state": "Done"}}}),
                json!({"id": 6, "at": 1005, "turn_id": "t1", "kind": {"Assistant": {"text": "answer", "streaming": false}}}),
                json!({"id": 7, "at": 1006, "turn_id": "t1", "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success", "output_tokens": 80}, "turn_cost": 0.12}}}),
                json!({"id": 8, "at": 1007, "turn_id": "t2", "kind": {"User": {"text": "second"}}}),
                json!({"id": 9, "at": 1008, "turn_id": "t2", "kind": {"TurnEnd": {"result": {"is_error": true, "subtype": "error_max_turns", "output_tokens": 10}, "turn_cost": 0.03}}}),
            ];
            let meta = json!({
                "id": "t-slim",
                "cwd": "/test",
                "provider": "hal.claude",
                "mode": "Ask",
                "total_cost": 0.15,
                "created_at": 1000,
                "updated_at": 1008,
                "forked_from_item": 1,
                "tokens": {
                    "requests": [
                        {"turn": "t1", "item": 5, "at_ms": 1_004_000u64, "model": "claude-sonnet-4-6", "in": 100, "out": 80, "read": 20}
                    ]
                },
                "items": [],
            });
            let split_items: Vec<(i64, String)> =
                items.iter().map(|it| (it["id"].as_i64().unwrap(), it.to_string())).collect();
            let w =
                ThreadWrite::split("t-slim".into(), meta.to_string(), split_items, true, Some(0));
            commit(&db, &[&w], &[], None).await.unwrap();

            // Compare slim read_turn_items reconciliation against full Value reconciliation.
            let c = db.connect().unwrap();
            let slim_rows = read_turn_items(&c, "t-slim").await.unwrap();
            let from_slim = crate::turn_usage::reconcile(&reconcile_input_from_rows(
                "t-slim", &meta, &slim_rows,
            ));
            let from_value =
                crate::turn_usage::reconcile(&reconcile_input("t-slim", &meta, &items));
            assert_eq!(from_slim.turns.len(), from_value.turns.len());
            assert_eq!(from_slim.turns.len(), 2);
            for (a, b) in from_slim.turns.iter().zip(&from_value.turns) {
                assert_eq!(a.turn_id, b.turn_id);
                assert_eq!(a.user_item, b.user_item);
                assert_eq!(a.end_item, b.end_item);
                assert_eq!(a.tool_call_count, b.tool_call_count);
                assert_eq!(a.status, b.status);
                assert_eq!(a.total_tokens(), b.total_tokens());
                assert_eq!(a.cost(), b.cost());
            }

            // Truncating off the second turn via incremental split write re-reconciles turns.
            let trunc =
                ThreadWrite::split("t-slim".into(), meta.to_string(), Vec::new(), false, Some(7));
            commit(&db, &[&trunc], &[], None).await.unwrap();
            let remaining = read_turns_rows(&c, "t-slim").await.unwrap();
            assert_eq!(remaining.len(), 1);

            drop(c);
            drop(db);
            fs::remove_dir_all(dir).unwrap();
        });
    }

    #[test]
    fn writer_cache_reuses_connection_and_recovers_after_error() {
        let (dir, db) = block_on(async {
            let dir = std::env::temp_dir().join(format!("hal-wcache-{}", uuid::Uuid::new_v4()));
            let (db, _, _) = open(&dir).await.unwrap();
            let mut cache = WriterCache { conn: None };

            let doc1 = json!({"id": "t1", "cwd": "/test", "mode": "Ask", "total_cost": 0.0, "created_at": 1, "updated_at": 1, "items": []});
            let w1 = ThreadWrite::new("t1".into(), serde_json::to_vec(&doc1).unwrap());
            cache.run(&db, async |conn| commit_on(conn, &[&w1], &[], None).await).await.unwrap();
            assert!(cache.conn.is_some());

            // Force an error with a broken write; `WriterCache::run` must
            // invalidate the cached connection automatically.
            let bad = ThreadWrite::new("broken".into(), b"not-json".to_vec());
            let err = cache.run(&db, async |conn| commit_on(conn, &[&bad], &[], None).await).await;
            assert!(err.is_err());
            assert!(cache.conn.is_none());

            // Next write reconnects cleanly and succeeds.
            let doc2 = json!({"id": "t2", "cwd": "/test", "mode": "Ask", "total_cost": 0.0, "created_at": 2, "updated_at": 2, "items": []});
            let w2 = ThreadWrite::new("t2".into(), serde_json::to_vec(&doc2).unwrap());
            cache.run(&db, async |conn| commit_on(conn, &[&w2], &[], None).await).await.unwrap();
            assert!(cache.conn.is_some());
            drop(cache);
            (dir, db)
        });

        let headers = load_headers_in(&db, &["t1", "t2"]).unwrap();
        assert_eq!(headers.len(), 2);
        assert!(headers["t1"].is_ok());
        assert!(headers["t2"].is_ok());

        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn load_headers_batches_live_threads_and_isolates_corrupt_rows() {
        let (dir, db, ids) = block_on(async {
            let dir = std::env::temp_dir().join(format!("hal-hdrs-{}", uuid::Uuid::new_v4()));
            let (db, _, _) = open(&dir).await.unwrap();
            let mut ids = Vec::with_capacity(101);
            for i in 0..101 {
                let id = format!("live-{i}");
                let doc = json!({
                    "id": id,
                    "cwd": "/test",
                    "mode": "Ask",
                    "total_cost": 0.0,
                    "created_at": 1700000000 + i,
                    "updated_at": 1700000000 + i,
                    "items": [
                        {"id": 1, "kind": {"Notice": {"text": "a", "error": false}}},
                        {"id": 2, "kind": {"Notice": {"text": "b", "error": false}}}
                    ],
                });
                let w = ThreadWrite::new(id.clone(), serde_json::to_vec(&doc).unwrap());
                commit(&db, &[&w], &[], None).await.unwrap();
                ids.push(id);
            }
            // Insert one corrupt metadata row directly.
            let c = db.connect().unwrap();
            c.execute("INSERT INTO threads(id, metadata) VALUES ('corrupt', '{bad')", ())
                .await
                .unwrap();
            drop(c);
            (dir, db, ids)
        });

        // Span past the 500-id chunk boundary so both chunks return real rows.
        let fillers: Vec<String> = (0..450).map(|i| format!("absent-{i}")).collect();
        let mut query_ids: Vec<&str> = Vec::with_capacity(553);
        query_ids.extend(ids[..100].iter().map(String::as_str));
        query_ids.extend(fillers.iter().map(String::as_str));
        query_ids.push("corrupt");
        query_ids.push(ids[100].as_str());
        query_ids.push("missing");
        assert!(query_ids.len() > 500);

        let loaded = load_headers_in(&db, &query_ids).unwrap();
        assert_eq!(loaded.len(), 102);
        assert!(!loaded.contains_key("missing"));
        assert!(loaded["corrupt"].is_err());
        for id in &ids {
            let (snap, count) = loaded[id].as_ref().unwrap();
            assert_eq!(snap.id, *id);
            assert_eq!(*count, 2);
        }

        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }
}
