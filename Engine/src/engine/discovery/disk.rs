use axum::body::Bytes;
use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

const IMAGE_BUDGET: i64 = 1024 * 1024 * 1024;
const META_BUDGET: i64 = 32 * 1024 * 1024;
const ENTRY_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Clone)]
pub(super) struct DiskCache(Arc<Inner>);
struct Inner {
    path: PathBuf,
    budgets: [i64; 2],
    connection: Mutex<Option<Open>>,
    retry_at: Mutex<Option<std::time::Instant>>,
    saving: AtomicUsize,
    saved: tokio::sync::Notify,
}
struct Open {
    c: Connection,
    used: [Option<i64>; 2],
    touched: std::collections::HashSet<(i64, String)>,
}
#[derive(Clone, Debug)]
pub(super) struct Saved {
    pub at: i64,
    pub value: Value,
}

impl DiskCache {
    pub fn new(path: PathBuf) -> Self {
        Self::with_budgets(path, [IMAGE_BUDGET, META_BUDGET])
    }
    fn with_budgets(path: PathBuf, budgets: [i64; 2]) -> Self {
        Self(Arc::new(Inner {
            path,
            budgets,
            connection: Mutex::new(None),
            retry_at: Mutex::new(None),
            saving: AtomicUsize::new(0),
            saved: tokio::sync::Notify::new(),
        }))
    }
    fn with<T>(&self, work: impl FnOnce(&mut Open) -> rusqlite::Result<T>) -> Option<T> {
        if self
            .0
            .retry_at
            .lock()
            .is_some_and(|at| at > std::time::Instant::now())
        {
            return None;
        }
        let mut slot = self.0.connection.lock();
        if self
            .0
            .retry_at
            .lock()
            .is_some_and(|at| at > std::time::Instant::now())
        {
            return None;
        }
        let result = (|| {
            if slot.is_none() {
                if let Some(parent) = self.0.path.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|_| rusqlite::Error::InvalidPath(parent.into()))?;
                }
                let c = Connection::open(&self.0.path)?;
                c.busy_timeout(Duration::from_millis(250))?;
                c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
                    CREATE TABLE IF NOT EXISTS entries_v1(kind INTEGER NOT NULL,key TEXT NOT NULL,body BLOB NOT NULL,mime TEXT NOT NULL,at INTEGER NOT NULL,used INTEGER NOT NULL,PRIMARY KEY(kind,key));
                    CREATE INDEX IF NOT EXISTS entries_lru_v1 ON entries_v1(kind,used);")?;
                *slot = Some(Open {
                    c,
                    used: [None, None],
                    touched: Default::default(),
                });
            }
            work(slot.as_mut().unwrap())
        })();
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                use rusqlite::ErrorCode::*;
                let wait = match error.sqlite_error_code() {
                    Some(DatabaseBusy | DatabaseLocked) if slot.is_some() => return None,
                    Some(DatabaseBusy | DatabaseLocked) => Duration::from_millis(300),
                    // Preserve the file and keep fallback memory/network access.
                    Some(DatabaseCorrupt | NotADatabase) => Duration::from_secs(300),
                    _ => Duration::from_secs(2),
                };
                *self.0.retry_at.lock() = Some(std::time::Instant::now() + wait);
                *slot = None;
                None
            }
        }
    }
    async fn read(&self, kind: i64, key: String) -> Option<(Vec<u8>, String, i64)> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.with(|Open { c, touched, .. }| {
            let row = c.query_row("SELECT body,mime,at FROM entries_v1 WHERE kind=?1 AND key=?2 AND length(body)<=?3", params![kind,key,ENTRY_LIMIT as i64], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
            // Reading a hit never needs SQLite's write lock. Apply recent
            // touches in a bounded batch on the next successful insert.
            if row.is_some() && touched.len()<256 {touched.insert((kind,key));}
            Ok(row)
        }).flatten()).await.ok().flatten()
    }
    async fn write(&self, kind: i64, key: String, body: Vec<u8>, mime: String, at: i64) {
        if body.is_empty() || body.len() > ENTRY_LIMIT {
            return;
        }
        let this = self.clone();
        let _ = tokio::task::spawn_blocking(move || this.with(|Open { c, used, touched }| {
            let slot = &mut used[kind as usize];
            let tx = c.transaction()?;
            if !touched.is_empty() {
                let now=chrono::Utc::now().timestamp_millis();
                let mut touch=tx.prepare_cached("UPDATE entries_v1 SET used=?3 WHERE kind=?1 AND key=?2 AND used<?3-60000")?;
                for (kind,key) in touched.iter() {touch.execute(params![kind,key,now])?;}
            }
            let mut total = match *slot {
                Some(total) => total,
                None => tx.query_row("SELECT COALESCE(SUM(length(body)),0) FROM entries_v1 WHERE kind=?1",[kind],|r|r.get(0))?,
            };
            let old: Option<i64> = tx.query_row("SELECT length(body) FROM entries_v1 WHERE kind=?1 AND key=?2",params![kind,key],|r|r.get(0)).optional()?;
            let size = body.len() as i64;
            if tx.execute("INSERT INTO entries_v1(kind,key,body,mime,at,used) VALUES(?1,?2,?3,?4,?5,?5) ON CONFLICT(kind,key) DO UPDATE SET body=excluded.body,mime=excluded.mime,at=excluded.at,used=excluded.used WHERE excluded.at>=entries_v1.at",params![kind,key,body,mime,at])? > 0 {
                total += size - old.unwrap_or(0);
            }
            let budget = this.0.budgets[kind as usize];
            while total > budget {
                let Some((row, length)) = tx.query_row("SELECT rowid,length(body) FROM entries_v1 WHERE kind=?1 ORDER BY used,key LIMIT 1",[kind],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?))).optional()? else { total = 0; break; };
                tx.execute("DELETE FROM entries_v1 WHERE rowid=?1",[row])?;
                total -= length;
            }
            tx.commit()?;
            touched.clear();

            *slot = Some(total);
            Ok(())
        })).await;
    }
    pub async fn image(&self, key: String) -> Option<(Bytes, String)> {
        let (body, mime, _) = self.read(0, key).await?;
        if body.is_empty() || !["image/jpeg", "image/png", "image/webp"].contains(&mime.as_str()) {
            return None;
        }
        Some((Bytes::from(body), mime))
    }

    pub fn save_image_later(&self, key: String, bytes: Bytes, mime: String) {
        if self
            .0
            .retry_at
            .lock()
            .is_some_and(|at| at > std::time::Instant::now())
        {
            return;
        }
        self.0.saving.fetch_add(1, Ordering::SeqCst);
        let this = self.clone();
        tokio::spawn(async move {
            this.write(
                0,
                key,
                bytes.to_vec(),
                mime,
                chrono::Utc::now().timestamp_millis(),
            )
            .await;
            if this.0.saving.fetch_sub(1, Ordering::SeqCst) == 1 {
                this.0.saved.notify_waiters();
            }
        });
    }
    #[cfg(test)]
    pub async fn flush(&self, limit: Duration) {
        let _ = tokio::time::timeout(limit, async {
            loop {
                let saved = self.0.saved.notified();
                if self.0.saving.load(Ordering::SeqCst) == 0 {
                    break;
                }
                saved.await;
            }
        })
        .await;
    }
    pub async fn metadata(&self, key: String) -> Option<Saved> {
        let (body, _, at) = self.read(1, key).await?;
        let value: Value = serde_json::from_slice(&body).ok()?;
        value.is_object().then_some(Saved { at, value })
    }
    pub async fn save_metadata(&self, key: String, value: &Value, at: i64) {
        if let Ok(body) = serde_json::to_vec(value) {
            self.write(1, key, body, "application/json".into(), at)
                .await;
        }
    }
}

pub(super) fn metadata_key(endpoint: &str, params: &serde_json::Map<String, Value>) -> bool {
    (params.contains_key("append_to_response")
        && crate::re!(r"^/(?:movie|tv|person)/[1-9][0-9]*$").is_match(endpoint))
        || crate::re!(r"^/collection/[1-9][0-9]*$").is_match(endpoint)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn cached_image_remains_readable_while_another_writer_is_busy() {
        let root = std::env::temp_dir().join(format!("tbot-disk-{:032x}", rand::random::<u128>()));
        let file = root.join("disk.sqlite");
        let disk = DiskCache::new(file.clone());
        disk.write(0, "cover".into(), vec![1, 2, 3], "image/png".into(), 1)
            .await;
        let lock = Connection::open(&file).unwrap();
        lock.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert_eq!(
            disk.image("cover".into()).await.unwrap().0.as_ref(),
            &[1, 2, 3]
        );
        disk.save_metadata("other".into(), &serde_json::json!({"id":1}), 2)
            .await;
        assert!(disk.image("cover".into()).await.is_some());
        lock.execute_batch("ROLLBACK").unwrap();
        disk.save_metadata("other".into(), &serde_json::json!({"id":2}), 3)
            .await;
        assert_eq!(disk.metadata("other".into()).await.unwrap().value["id"], 2);
        drop((lock, disk));
        std::fs::remove_dir_all(root).unwrap();
    }
}
