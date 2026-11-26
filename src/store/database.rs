//! Conversation metadata and ordered transcript items share one transaction.
//! A schema version of zero is importable only when the database is empty.
use std::{fs, io::ErrorKind, path::Path, sync::OnceLock};

use anyhow::{Context as _, Result, bail, ensure};
use futures::executor::block_on;
use serde_json::Value;
use turso::{Builder, Connection, Database};

use super::{Index, ThreadSnapshot, ThreadWrite};

static DATABASE: OnceLock<Database> = OnceLock::new();
pub const NAME: &str = "conversations.sqlite";

pub fn initialize(dir: &Path) -> Result<Index> {
    let (db, index, fresh) = block_on(open(dir))?;
    ensure!(DATABASE.set(db).is_ok(), "conversation store already initialized");
    super::FIRST_RUN.get_or_init(|| fresh);
    Ok(index)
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

async fn open(dir: &Path) -> Result<(Database, Index, bool)> {
    fs::create_dir_all(dir)?;
    let path = dir.join(NAME);
    let db = Builder::new_local(path.to_str().context("invalid database path")?).build().await?;
    let mut conn = writer(&db).await?;
    let mut rows = conn.query("PRAGMA user_version", ()).await?;
    let version: i64 = rows.next().await?.context("missing schema version")?.get(0)?;
    drop(rows);
    let fresh = match version {
        1 => false,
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
            let fresh = import(&tx, dir).await?;
            tx.execute("PRAGMA user_version=1", ()).await?;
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
        fs::File::open(&temporary)?.sync_all()?;
        fs::rename(&temporary, backup)?;
        conn.execute("DELETE FROM settings WHERE key='import_backup_pending'", ()).await?;
    }
    let index = index_text(&conn).await?;
    Ok((db, serde_json::from_str(&index)?, fresh))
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

    let entries = match fs::read_dir(dir.join("threads")) {
        Ok(entries) => Some(entries),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => return Err(err.into()),
    };
    for entry in entries.into_iter().flatten() {
        let path = entry?.path();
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
    let mut items = Vec::new();
    let mut rows = c
        .query("SELECT position,payload FROM items WHERE thread_id=? ORDER BY position", [id])
        .await?;
    while let Some(row) = rows.next().await? {
        ensure!(usize::try_from(row.get::<i64>(0)?)? == items.len(), "missing item in thread {id}");
        items.push(serde_json::from_str(&row.get::<String>(1)?)?);
    }
    document["items"] = Value::Array(items);
    Ok(Some(document))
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

// The prefix before 'from' was already committed. Each write includes any
// unacknowledged earlier changes, so a newer batch may safely overtake it.
async fn put(c: &Connection, w: &ThreadWrite) -> Result<()> {
    let mut doc: Value = serde_json::from_slice(&w.bytes)?;
    ensure!(doc["id"].as_str() == Some(&w.id), "thread ID mismatch");
    let Value::Array(items) = doc["items"].take() else { bail!("missing transcript") };
    if w.from > 0 {
        let prefix = c
            .query(
                "SELECT 1 FROM items WHERE thread_id=? AND position=?",
                (w.id.as_str(), i64::try_from(w.from - 1)?),
            )
            .await?
            .next()
            .await?;
        ensure!(prefix.is_some(), "missing transcript prefix for thread {}", w.id);
    }
    doc["items"] = Value::Array(Vec::new());
    c.execute("INSERT INTO threads(id,metadata) VALUES (?,?) ON CONFLICT(id) DO UPDATE SET metadata=excluded.metadata WHERE metadata<>excluded.metadata",
        (w.id.as_str(),doc.to_string())).await?;
    {
        c.execute(
            "DELETE FROM items WHERE thread_id=? AND position>=?",
            (w.id.as_str(), i64::try_from(w.from)?),
        )
        .await?;
        let mut insert = c.prepare("INSERT INTO items VALUES (?,?,?,?)").await?;
        for (n, item) in items.into_iter().enumerate() {
            insert
                .execute((
                    w.id.as_str(),
                    i64::try_from(w.from + n)?,
                    item["id"].as_i64().context("invalid item ID")?,
                    item.to_string(),
                ))
                .await?;
        }
    }
    Ok(())
}

pub(super) async fn commit(
    db: &Database,
    writes: &[&ThreadWrite],
    deleted: &[&str],
    index: Option<&[u8]>,
) -> Result<()> {
    let mut c = writer(db).await?;
    let tx = c.transaction().await?;
    for w in writes {
        put(&tx, w).await?;
    }
    for id in deleted {
        tx.execute("DELETE FROM threads WHERE id=?", [*id]).await?;
    }
    if let Some(bytes) = index {
        tx.execute(
            "UPDATE settings SET value=?1 WHERE key='index' AND value<>?1",
            [std::str::from_utf8(bytes)?],
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
            write.from = 1;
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
}
