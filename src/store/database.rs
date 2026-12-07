//! Conversation metadata and ordered transcript items share one transaction.
//! A schema version of zero is importable only when the database is empty.
use std::{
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
use turso::{Builder, Connection, Database};

use super::{Index, ThreadSnapshot, ThreadWrite};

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

/// Held while a requirement is written, and by a restart in place from its
/// check of the store's requirements until it `exec`s ([`requirement_gate`]).
/// One lock order: this gate, then the save's `WRITE` (the restart saves
/// under it). Nothing takes the gate while holding `WRITE`: [`commit`]
/// never takes it, and [`require_accounts`] runs outside a save.
static REQUIREMENT_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// Moves on with every requirement written ([`requirements_generation`]).
static REQUIREMENTS_GENERATION: AtomicU64 = AtomicU64::new(0);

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
    let guarded = block_on(accounts_guarded(&db))?;
    crate::agent::accounts::restore(guarded, dir);
    ensure!(DATABASE.set(db).is_ok(), "conversation store already initialized");
    super::FIRST_RUN.get_or_init(|| fresh);
    Ok(index)
}

/// Whether the store's downgrade guard for provider accounts is set
/// ([`require_accounts`]).
async fn accounts_guarded(db: &Database) -> Result<bool> {
    let conn = db.connect()?;
    let mut rows = conn.query("SELECT 1 FROM settings WHERE key = ?1", [REQUIRES_ACCOUNTS]).await?;
    Ok(rows.next().await?.is_some())
}

pub(super) fn database() -> Result<&'static Database> {
    DATABASE.get().context("conversation store is not open")
}

async fn writer(db: &Database) -> Result<Connection> {
    let c = db.connect()?;
    c.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL; PRAGMA fullfsync=ON;")
        .await?;
    Ok(c)
}

/// Persist the downgrade guard before acknowledging account data that needs it.
/// Call from a background task. The marker lives in SQLite with the data it
/// protects, so reopening the store or restoring a database backup keeps it.
/// The account lists themselves aren't kept here: `hal query` reads every table
/// (`agent::accounts` keeps them in a file of their own).
pub fn require_accounts() -> Result<()> {
    let _gate = REQUIREMENT_GATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let written = database().and_then(|db| block_on(record_requirement(db, REQUIRES_ACCOUNTS)));
    REQUIREMENTS_GENERATION.fetch_add(1, Ordering::AcqRel);
    written
}

/// The gate a restart in place holds from its last look at
/// [`requirements_generation`] until it `exec`s, so no requirement lands in
/// between: `None` while one is being written (try again shortly). Never
/// blocks.
pub fn requirement_gate() -> Option<std::sync::MutexGuard<'static, ()>> {
    match REQUIREMENT_GATE.try_lock() {
        Ok(gate) => Some(gate),
        Err(std::sync::TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// Moves on each time a requirement is written: a restart in place checks
/// the new build again if it moved since its check ([`build_supports`]).
pub fn requirements_generation() -> u64 {
    REQUIREMENTS_GENERATION.load(Ordering::Acquire)
}

/// The features this build can open a store marked with
/// (`requires:<feature>`). A newer build that needs more adds to it.
pub const SUPPORTED_FEATURES: &[&str] = &["accounts"];

/// Each supported feature's marker, kept in the binary so a restart in
/// place can tell whether the build it's about to `exec` opens this store
/// ([`build_supports`]). One literal per feature, written whole: the
/// marker text must appear in no build that lacks the feature.
#[used]
static FEATURE_MARKERS: [&str; 1] = ["hal-store-feature=accounts;"];

/// What a build's binary must contain to support `feature`.
fn marker(feature: &str) -> String {
    format!("hal-store-feature={feature};")
}

/// Whether the build at `exe` opens this store: `Err` names the first
/// feature the store needs that the build lacks (one from before the
/// feature had a marker counts as lacking it, rightly: it refuses every
/// `requires:` key). Reads the whole binary: off the main thread.
pub fn build_supports(exe: &Path) -> std::result::Result<(), String> {
    let required =
        required_features().map_err(|err| format!("Couldn't read the store's needs: {err:#}"))?;
    if required.is_empty() {
        return Ok(());
    }
    let binary = fs::read(exe).map_err(|err| format!("Couldn't read {}: {err}", exe.display()))?;
    match lacking(&binary, &required) {
        Some(feature) => Err(format!(
            "The build at {} can't open this app's data (it needs “{feature}” support, which \
             that build predates). Not restarting into it: install a newer build.",
            exe.display()
        )),
        None => Ok(()),
    }
}

/// The first of `required` whose marker `binary` lacks.
fn lacking<'a>(binary: &[u8], required: &'a [String]) -> Option<&'a str> {
    required
        .iter()
        .find(|f| memchr::memmem::find(binary, marker(f).as_bytes()).is_none())
        .map(String::as_str)
}

/// The features the open store is marked as needing (`requires:<feature>`),
/// for checking a build before restarting into it. Call off the main thread.
pub fn required_features() -> Result<Vec<String>> {
    block_on(async {
        let conn = database()?.connect()?;
        let mut rows = conn
            .query("SELECT key FROM settings WHERE key GLOB 'requires:*' ORDER BY key", ())
            .await?;
        let mut features = Vec::new();
        while let Some(row) = rows.next().await? {
            let key: String = row.get(0)?;
            features.push(key.trim_start_matches("requires:").to_owned());
        }
        Ok(features)
    })
}

/// Every account id a saved thread names, whichever its provider: the one
/// it's bound to, and any its history keeps (`account` or `…_account`, at
/// any depth: past sessions a fork goes back to, archived threads too).
/// Ids a recovered list keeps as removed, so none names another login
/// (`agent::accounts::settings`). A row that can't be read fails it. Call
/// off the main thread.
pub fn bound_accounts() -> Result<std::collections::BTreeSet<String>> {
    block_on(async { bound_accounts_in(database()?).await })
}

async fn bound_accounts_in(db: &Database) -> Result<std::collections::BTreeSet<String>> {
    let conn = db.connect()?;
    let mut rows = conn
        .query(
            "SELECT DISTINCT j.value FROM threads, json_tree(threads.metadata) AS j \
             WHERE j.type = 'text' AND (j.key = 'account' OR j.key LIKE '%\\_account' ESCAPE '\\')",
            (),
        )
        .await?;
    let mut ids = std::collections::BTreeSet::new();
    while let Some(row) = rows.next().await? {
        ids.insert(row.get::<String>(0)?);
    }
    Ok(ids)
}

async fn record_requirement(db: &Database, key: &str) -> Result<()> {
    let conn = writer(db).await?;
    conn.execute("INSERT INTO settings VALUES (?, '1') ON CONFLICT(key) DO NOTHING", [key]).await?;
    Ok(())
}

async fn check_requirements(conn: &Connection) -> Result<()> {
    check_requirements_of(conn, SUPPORTED_FEATURES).await
}

/// [`check_requirements`] for a build that knows `supported`.
async fn check_requirements_of(conn: &Connection, supported: &[&str]) -> Result<()> {
    let mut rows =
        conn.query("SELECT key FROM settings WHERE key GLOB 'requires:*' ORDER BY key", ()).await?;
    while let Some(row) = rows.next().await? {
        let key: String = row.get(0)?;
        let feature = key.trim_start_matches("requires:");
        if !supported.contains(&feature) {
            bail!("This data needs a newer Halicarnassus (required feature: {feature}).");
        }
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
                let doc = read_document(&tx, id).await?;
                if let Some(mut doc) = doc {
                    let items = match doc["items"].take() {
                        Value::Array(items) => items,
                        _ => Vec::new(),
                    };
                    sync_turns(&tx, id, &doc, &items).await?;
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
        fs::File::open(&temporary)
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

async fn read_document(c: &Connection, id: &str) -> Result<Option<Value>> {
    let mut rows = c.query("SELECT metadata FROM threads WHERE id=?", [id]).await?;
    let Some(row) = rows.next().await? else { return Ok(None) };
    let mut document: Value = serde_json::from_str(&row.get::<String>(0)?)?;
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

/// Reads of one saved transcript. Clones share the database, while each
/// read opens its own connection (including on a background executor).
#[derive(Clone)]
pub struct ThreadReader {
    id: String,
    db: Database,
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

async fn put_metadata(c: &Connection, id: &str, doc: &Value) -> Result<bool> {
    // A quit/restart collects even unchanged threads. Avoid rewriting
    // their metadata pages, and never recreate a missing transcript.
    let row = c
        .query("SELECT metadata FROM threads WHERE id=?", [id])
        .await?
        .next()
        .await?
        .with_context(|| format!("missing thread {id}"))?;
    let previous: Value = serde_json::from_str(&row.get::<String>(0)?)?;
    if previous == *doc {
        return Ok(false);
    }
    c.execute("UPDATE threads SET metadata=? WHERE id=?", (doc.to_string(), id)).await?;
    // Only `TURNS_META_KEYS` feed `reconcile_input`. A rename does
    // not require opening every payload, even if one is unreadable.
    let mut changed = false;
    if any_meta_key_changed(&previous, doc, &TURNS_META_KEYS) {
        let stored = read_items(c, id).await?;
        changed = sync_turns(c, id, doc, &stored).await?;
    }
    if !changed
        && any_meta_key_changed(&previous, doc, &THREAD_STATS_META_KEYS)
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
        let affected = serde_json::from_str::<Value>(&raw)
            .map_or(true, |payload| item_affects_turns(&payload));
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
    let mut doc: Value = serde_json::from_slice(&w.bytes)?;
    ensure!(doc["id"].as_str() == Some(&w.id), "thread ID mismatch");
    if doc["account_from_folder"] == Value::Bool(true) {
        // An import waiting for its folder's account: a build without
        // accounts would resume it from wherever it finds the session, so
        // the store needs accounts from the same transaction on. The import
        // wrote the marker before (`import::create`): this only makes sure,
        // and announces nothing.
        c.execute(
            "INSERT INTO settings VALUES (?, '1') ON CONFLICT(key) DO NOTHING",
            [REQUIRES_ACCOUNTS],
        )
        .await?;
    }
    let Value::Array(items) = doc["items"].take() else { bail!("missing transcript") };
    doc["items"] = Value::Array(Vec::new());
    let Some(from) = w.from else {
        ensure!(items.is_empty(), "metadata write contains items");
        return put_metadata(c, &w.id, &doc).await;
    };
    if from > 0 {
        let prefix = c
            .query(
                "SELECT 1 FROM items WHERE thread_id=? AND position=?",
                (w.id.as_str(), i64::try_from(from - 1)?),
            )
            .await?
            .next()
            .await?;
        ensure!(prefix.is_some(), "missing transcript prefix for thread {}", w.id);
    }
    let previous: Option<Value> = {
        let mut rows = c.query("SELECT metadata FROM threads WHERE id=?", [w.id.as_str()]).await?;
        rows.next()
            .await?
            .map(|row| -> Result<Value> { Ok(serde_json::from_str(&row.get::<String>(0)?)?) })
            .transpose()?
    };
    match &previous {
        None => {
            c.execute(
                "INSERT INTO threads(id,metadata) VALUES (?,?)",
                (w.id.as_str(), doc.to_string()),
            )
            .await?;
        }
        Some(prev) if prev != &doc => {
            c.execute("UPDATE threads SET metadata=? WHERE id=?", (doc.to_string(), w.id.as_str()))
                .await?;
        }
        Some(_) => {}
    }
    let turns_meta_dirty =
        previous.as_ref().is_none_or(|p| any_meta_key_changed(p, &doc, &TURNS_META_KEYS));
    let stats_meta_dirty =
        previous.as_ref().is_some_and(|p| any_meta_key_changed(p, &doc, &THREAD_STATS_META_KEYS));
    let resync_turns = from > 0
        && (turns_meta_dirty
            || items.iter().any(item_affects_turns)
            || replaced_suffix_affects_turns(c, &w.id, from).await?);
    {
        c.execute(
            "DELETE FROM items WHERE thread_id=? AND position>=?",
            (w.id.as_str(), i64::try_from(from)?),
        )
        .await?;
        let mut insert = c.prepare("INSERT INTO items VALUES (?,?,?,?)").await?;
        for (n, item) in items.iter().enumerate() {
            insert
                .execute((
                    w.id.as_str(),
                    i64::try_from(from + n)?,
                    item["id"].as_i64().context("invalid item ID")?,
                    item.to_string(),
                ))
                .await?;
        }
    }
    let mut changed = if from == 0 {
        sync_turns(c, &w.id, &doc, &items).await?
    } else if resync_turns {
        let all_items = read_items(c, &w.id).await?;
        sync_turns(c, &w.id, &doc, &all_items).await?
    } else {
        false
    };
    if !changed && stats_meta_dirty && has_turns(c, &w.id).await? {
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
pub(super) async fn sync_turns(
    c: &Connection,
    thread_id: &str,
    metadata: &Value,
    items: &[Value],
) -> Result<bool> {
    let input = reconcile_input(thread_id, metadata, items);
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

pub(super) fn reconcile_input(
    thread_id: &str,
    metadata: &Value,
    items: &[Value],
) -> crate::turn_usage::ReconcileInput {
    let default_provider = metadata
        .get("provider")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("hal.claude")
        .to_owned();
    let forked_from_item = metadata.get("forked_from_item").and_then(Value::as_u64);
    let (users, tool_calls, turn_ends) = parse_items(items, forked_from_item);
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

fn parse_and_resolve_prices(
    metadata: &Value,
    default_provider: &str,
    requests: &[crate::turn_usage::RequestInput],
    summaries: &[crate::turn_usage::TurnSummaryInput],
) -> Vec<crate::turn_usage::ModelPriceEntry> {
    let mut prices = Vec::new();
    if let Some(turns) = metadata.get("turns").and_then(Value::as_array) {
        for turn in turns {
            let Some(turn_id) = turn.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(map) = turn.get("model_prices").and_then(Value::as_object) else {
                continue;
            };
            for (model, val) in map {
                let Some(input_per_m) = val.get("in").and_then(Value::as_f64) else {
                    continue;
                };
                let Some(output_per_m) = val.get("out").and_then(Value::as_f64) else {
                    continue;
                };
                let rate = crate::turn_usage::ModelRate {
                    input_per_m,
                    output_per_m,
                    cache_read_per_m: val.get("read").and_then(Value::as_f64),
                    cache_write_5m_per_m: val.get("w5m").and_then(Value::as_f64),
                    cache_write_1h_per_m: val.get("w1h").and_then(Value::as_f64),
                };
                if rate.is_valid() {
                    prices.push(crate::turn_usage::ModelPriceEntry {
                        turn_id: Some(turn_id.to_owned()),
                        model: model.clone(),
                        effective_from: None,
                        rate,
                    });
                }
            }
        }
    }
    let models = requests
        .iter()
        .map(|r| r.model.as_str())
        .chain(summaries.iter().flat_map(|s| s.models.iter().map(|m| m.model.as_str())));
    prices.extend(crate::pricing::catalog_entries_for(default_provider, models));
    prices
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
    block_on(backfill_pricing_in(db, &fp))
}

pub(super) async fn backfill_pricing_in(db: &Database, fingerprint: &str) -> Result<usize> {
    let mut c = writer(db).await?;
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
        let doc = read_document(&tx, id).await?;
        if let Some(mut doc) = doc {
            let items = match doc["items"].take() {
                Value::Array(items) => items,
                _ => Vec::new(),
            };
            if sync_turns(&tx, id, &doc, &items).await? {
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

async fn commit_inner(
    db: &Database,
    writes: &[&ThreadWrite],
    deleted: &[&str],
    index: Option<&[u8]>,
) -> Result<bool> {
    let mut c = writer(db).await?;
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

/// Takes no lock but the store's own: a restart in place saves through it
/// while holding [`requirement_gate`], and the save thread calls it holding
/// the store's `WRITE` lock. The one order is the gate, then `WRITE`; the
/// marker an import needs is written before its row is saved
/// ([`require_accounts`], from `import::create`), so a commit never needs
/// the gate.
pub(super) async fn commit(
    db: &Database,
    writes: &[&ThreadWrite],
    deleted: &[&str],
    index: Option<&[u8]>,
) -> Result<()> {
    if commit_inner(db, writes, deleted, index).await? {
        bump_turns_revision();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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

    /// #440: a thread whose transcript isn't loaded yet (an idle one after
    /// a restart) is as bound as once it is, so a plugin's model change
    /// can't move it to another provider in between. Saved before `bound`
    /// was kept, a transcript counts; saved after, the flag does.
    #[test]
    fn a_lazily_restored_thread_stays_bound() {
        use crate::thread::{Handover, Thread};
        use gpui::AppContext as _;

        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let (db, _, _) = block_on(open(&dir)).unwrap();
        // An import: a conversation, but no session to resume.
        let legacy = json!({"id":"a","cwd":"/test","provider":"hal.claude","model":"hal.claude:opus",
            "mode":"Ask","total_cost":0.0,"created_at":1,"updated_at":2,
            "items":[{"id":1,"kind":{"User":{"text":"hello"}}}]});
        // Saved since, unbound: a notice alone doesn't bind it.
        let unbound = json!({"id":"b","cwd":"/test","provider":"hal.claude","model":"hal.claude:opus",
            "mode":"Ask","total_cost":0.0,"created_at":1,"updated_at":2,"bound":false,
            "items":[{"id":1,"kind":{"Notice":{"text":"hi","error":false}}}]});
        let writes = [
            ThreadWrite::new("a".into(), serde_json::to_vec(&legacy).unwrap()),
            ThreadWrite::new("b".into(), serde_json::to_vec(&unbound).unwrap()),
        ];
        block_on(commit(&db, &[&writes[0], &writes[1]], &[], None)).unwrap();
        let app = gpui::TestAppContext::single();
        let reader = |id: &str| ThreadReader { id: id.into(), db: db.clone() };
        let (thread, load) = app.update(|cx| {
            let thread = cx.new(|_| Thread::restore(reader("a"), false).unwrap().unwrap());
            let load = thread.update(cx, |t, cx| {
                assert!(t.history_deferred(), "the transcript waits");
                assert!(t.is_bound());
                let moved = t.set_model(Some("hal.codex:gpt".into()), Handover::Unconfirmed, cx);
                assert!(moved.is_err());
                assert_eq!(t.provider.as_deref(), Some("hal.claude"));
                t.load_history(cx).unwrap()
            });
            (thread, load)
        });
        app.run_until_parked();
        block_on(load).unwrap();
        app.update(|cx| {
            thread.update(cx, |t, _| {
                assert!(!t.history_deferred(), "loaded");
                assert!(t.is_bound());
                // Saved with the flag from now on.
                t.mark_persist_dirty();
                let write = t.encode_changes(true).unwrap();
                block_on(commit(&db, &[&write], &[], None)).unwrap();
            });
            let c = db.connect().unwrap();
            let saved = block_on(read_document(&c, "a")).unwrap().unwrap();
            assert_eq!(saved["bound"], true);
            let b = Thread::restore(reader("b"), false).unwrap().unwrap();
            assert!(!b.is_bound(), "saved unbound, with a transcript of notices");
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
    fn a_build_is_checked_for_the_stores_features_before_a_restart() {
        // Every feature this build supports has its marker, and the marker
        // is in the binary itself.
        for feature in SUPPORTED_FEATURES {
            assert!(FEATURE_MARKERS.contains(&marker(feature).as_str()), "{feature}");
        }
        let exe = std::env::current_exe().unwrap();
        let binary = fs::read(&exe).unwrap();
        let required = vec!["accounts".to_owned()];
        assert_eq!(lacking(&binary, &required), None);
        // An older build, without the marker, is refused; so is one lacking
        // a feature added later.
        assert_eq!(lacking(b"an older build", &required), Some("accounts"));
        let later = vec!["accounts".to_owned(), "future-feature".to_owned()];
        assert_eq!(lacking(&binary, &later), Some("future-feature"));
        assert_eq!(lacking(b"", &[]), None);
    }

    /// The guard is kept in the store and comes back at the next launch:
    /// "were accounts used" never depends on a provider having said so
    /// yet. The account lists, which name each account's folder, are kept
    /// beside it, never where `hal query` reads.
    #[test]
    fn the_account_lists_stay_out_of_hal_query() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        block_on(async {
            let (db, _, _) = open(&dir).await.unwrap();
            assert!(!accounts_guarded(&db).await.unwrap());
            record_requirement(&db, REQUIRES_ACCOUNTS).await.unwrap();
            crate::agent::accounts::keep_list_for_test(&dir, "/Users/me/.claude-work");
            drop(db);
            let (db, _, _) = open(&dir).await.expect("this build supports accounts");
            assert!(accounts_guarded(&db).await.unwrap());
            for sql in [
                "SELECT key, value FROM settings",
                "SELECT type, name, sql FROM sqlite_schema",
                "SELECT * FROM thread_stats",
            ] {
                let seen = super::super::query::execute(&db, sql, "json").await.unwrap();
                assert!(!seen.contains(".claude-work"), "{sql}: {seen}");
            }
        });
        let kept = fs::read_to_string(dir.join("accounts.json")).unwrap();
        assert!(kept.contains("/Users/me/.claude-work"), "kept beside the store");
        fs::remove_dir_all(dir).unwrap();
    }

    /// A restart in place holds the gate from its last look at the
    /// requirements until it `exec`s: no guard is written meanwhile, and one
    /// being written makes it wait.
    #[test]
    fn a_requirement_write_and_a_restart_take_turns() {
        let gate = requirement_gate().expect("nothing is being written");
        assert!(requirement_gate().is_none(), "held until the exec");
        drop(gate);
        let before = requirements_generation();
        // A write (it fails: no store is open in tests) still moves the
        // generation on, so a restart checks the build again.
        assert!(require_accounts().is_err());
        assert!(requirements_generation() > before);
        assert!(requirement_gate().is_some());
    }

    /// An import waiting for its folder's account marks the store as
    /// needing accounts in the transaction that saves it: a build without
    /// accounts never opens a store with it. A save that fails leaves
    /// neither.
    #[test]
    #[expect(
        clippy::await_holding_lock,
        reason = "a restart in place saves while it holds the gate: the case under test"
    )]
    fn an_import_waiting_for_its_account_marks_the_store_with_it() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let thread = |id: &str, waiting: bool| {
            let doc = json!({"id":id,"cwd":"/test","mode":"Ask","total_cost":0.0,"created_at":1,
                "updated_at":2,"session_id":"abc","session_dir":"/Users/me/.claude-work",
                "account_from_folder":waiting,"items":[]});
            ThreadWrite::new(id.into(), serde_json::to_vec(&doc).unwrap())
        };
        block_on(async {
            let (db, _, _) = open(&dir).await.unwrap();
            // Fails within the transaction (a write for a missing prefix).
            let mut broken = thread("b", false);
            broken.from = Some(3);
            assert!(commit(&db, &[&thread("a", true), &broken], &[], None).await.is_err());
            assert!(!accounts_guarded(&db).await.unwrap(), "no marker without the row");
            let c = db.connect().unwrap();
            let rows = c.query("SELECT id FROM threads", ()).await.unwrap().next().await.unwrap();
            assert!(rows.is_none(), "no row without the marker");
            // An ordinary thread marks nothing.
            commit(&db, &[&thread("c", false)], &[], None).await.unwrap();
            assert!(!accounts_guarded(&db).await.unwrap());
            // The same words inside a transcript item aren't the thread's.
            let nested = json!({"id":"n","cwd":"/test","mode":"Ask","total_cost":0.0,
                "created_at":1,"updated_at":2,"items":[{"id":1,"kind":{"Tool":{"id":"t",
                "name":"Bash","input":{"account_from_folder":true},"output":null}}}]});
            let nested = ThreadWrite::new("n".into(), serde_json::to_vec(&nested).unwrap());
            commit(&db, &[&nested], &[], None).await.unwrap();
            assert!(!accounts_guarded(&db).await.unwrap(), "a tool's input marks nothing");
            // A restart in place saves while it holds the gate: the commit
            // takes no lock of its own, so it doesn't wait on itself.
            let gate = loop {
                // Another test's `require_accounts` may hold it a moment.
                if let Some(gate) = requirement_gate() {
                    break gate;
                }
                std::thread::yield_now();
            };
            commit(&db, &[&thread("a", true)], &[], None).await.unwrap();
            drop(gate);
            assert!(accounts_guarded(&db).await.unwrap());
            // A build without accounts refuses it; this one opens it.
            let old = check_requirements_of(&db.connect().unwrap(), &[]).await;
            assert!(old.unwrap_err().to_string().contains("accounts"));
            drop(db);
            open(&dir).await.expect("this build supports accounts");
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_accounts_threads_are_bound_to_are_listed() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let thread = |id: &str, account: serde_json::Value| {
            let doc = json!({"id":id,"cwd":"/test","mode":"Ask","total_cost":0.0,"created_at":1,
                "updated_at":2,"account":account,"items":[]});
            ThreadWrite::new(id.into(), serde_json::to_vec(&doc).unwrap())
        };
        block_on(async {
            let (db, _, _) = open(&dir).await.unwrap();
            // Handed over from Old to another provider: only its past
            // session names it (a fork from before goes back to it).
            let handed = ThreadWrite::new(
                "e".into(),
                serde_json::to_vec(&json!({"id":"e","cwd":"/test","mode":"Ask","total_cost":0.0,
                    "created_at":1,"updated_at":2,"account":null,"items":[],
                    "past_sessions":[{"provider":"hal.claude","session":"s1","account":"old"}],
                    "awaited_account":"queued"}))
                .unwrap(),
            );
            let writes = [
                thread("a", json!("work")),
                thread("b", json!("work")),
                thread("c", json!("personal")),
                thread("d", serde_json::Value::Null),
                handed,
            ];
            commit(&db, &writes.iter().collect::<Vec<_>>(), &[], None).await.unwrap();
            let ids: Vec<String> = bound_accounts_in(&db).await.unwrap().into_iter().collect();
            assert_eq!(ids, ["old", "personal", "queued", "work"]);
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_store_marked_for_accounts_opens_here() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        block_on(async {
            let (db, _, _) = open(&dir).await.unwrap();
            record_requirement(&db, REQUIRES_ACCOUNTS).await.unwrap();
            drop(db);
            let (db, _, fresh) = open(&dir).await.expect("this build supports accounts");
            assert!(!fresh);
            // A feature added later still stops it.
            record_requirement(&db, "requires:future-feature").await.unwrap();
            drop(db);
            let err = open(&dir).await.err().expect("marked database opened");
            assert!(err.to_string().contains("future-feature"), "{err}");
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

    #[test]
    fn backfill_pricing_updates_missing_price_turns_and_skips_when_fingerprint_matches() {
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
            // Seed a Codex turn using a model in the bundled catalog (gpt-5.3-codex),
            // initially stored with missing_price in `turns` (as before pricing existed).
            let doc = json!({
                "id": "tc", "cwd": "/p", "provider": "hal.codex", "mode": "Auto",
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
                 VALUES ('tc', 0, 'legacy:tc:item:2', 'hal.codex', 'completed', 'derived', 1, 'missing_price', 0, 1, 1, 0, 0)",
                (),
            )
            .await
            .unwrap();
            drop(c);

            // First backfill re-reconciles `tc` using bundled pricing.json and bumps revision.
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
                bytes: serde_json::to_vec(m).unwrap(),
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
                bytes: serde_json::to_vec(&empty).unwrap(),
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
}
