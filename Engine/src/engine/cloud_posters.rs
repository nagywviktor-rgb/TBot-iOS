use super::Shared;
use axum::body::Bytes;
use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Weak},
};

const MAX_IMAGE: usize = 8 * 1024 * 1024;
#[derive(Clone)]
pub(crate) struct Cache(Arc<Inner>);
struct Inner {
    path: PathBuf,
    connection: Mutex<Option<Connection>>,
    locks: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
}
#[derive(Clone, Debug)]
pub(crate) struct Lease {
    account: String,
    item: String,
    name: String,
    revision: String,
    key: Option<String>,
}
#[derive(Clone)]
pub(crate) struct Artwork {
    pub metadata: Value,
    pub bytes: Bytes,
    pub mime: String,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Stats {
    pub size: Option<f64>,
    pub mbps: Option<f64>,
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum Stat {
    Size,
    Mbps,
}

pub(crate) fn cache(engine: &Shared) -> Cache {
    engine
        .ext(|| Cache::new(engine.paths.data.join("cache/cloud-posters.sqlite")))
        .as_ref()
        .clone()
}

impl Cache {
    fn new(path: PathBuf) -> Self {
        Self(Arc::new(Inner {
            path,
            connection: Mutex::new(None),
            locks: Mutex::new(HashMap::new()),
        }))
    }
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, String> {
        let owned = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut slot = owned.0.connection.lock();
            if slot.is_none() {
                if let Some(parent) = owned.0.path.parent() { std::fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
                let connection = Connection::open(&owned.0.path).map_err(|e|e.to_string())?;
                connection.busy_timeout(std::time::Duration::from_secs(2)).map_err(|e|e.to_string())?;
                connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
                    CREATE TABLE IF NOT EXISTS accounts(account TEXT PRIMARY KEY,issued INTEGER NOT NULL,applied INTEGER NOT NULL);
                    CREATE TABLE IF NOT EXISTS scopes(account TEXT NOT NULL,role TEXT NOT NULL,parent TEXT NOT NULL,PRIMARY KEY(account,role));
                    CREATE TABLE IF NOT EXISTS items(account TEXT NOT NULL,item TEXT NOT NULL,parent TEXT NOT NULL,name TEXT NOT NULL,revision TEXT NOT NULL,poster TEXT,previous TEXT,PRIMARY KEY(account,item));
                    CREATE INDEX IF NOT EXISTS items_poster ON items(poster);
                    CREATE INDEX IF NOT EXISTS items_previous ON items(previous);
                    CREATE TABLE IF NOT EXISTS saves(id TEXT NOT NULL,account TEXT NOT NULL,hash TEXT NOT NULL,parent TEXT NOT NULL,name TEXT NOT NULL,before_ids TEXT NOT NULL,identity TEXT NOT NULL,PRIMARY KEY(account,id));
                    CREATE TABLE IF NOT EXISTS selections(account TEXT NOT NULL,item TEXT NOT NULL,revision TEXT NOT NULL,identity_key TEXT NOT NULL,identity TEXT NOT NULL,PRIMARY KEY(account,item,revision,identity_key));
                    CREATE TABLE IF NOT EXISTS posters(key TEXT PRIMARY KEY,metadata TEXT NOT NULL,body BLOB NOT NULL,mime TEXT NOT NULL,digest TEXT NOT NULL);
                    CREATE TABLE IF NOT EXISTS stats(account TEXT NOT NULL,item TEXT NOT NULL,size REAL,mbps REAL,PRIMARY KEY(account,item));
                    CREATE TABLE IF NOT EXISTS listings(account TEXT PRIMARY KEY,body TEXT NOT NULL,at INTEGER NOT NULL);
                    CREATE TABLE IF NOT EXISTS named(name TEXT PRIMARY KEY,poster TEXT NOT NULL,at INTEGER NOT NULL);
                    CREATE INDEX IF NOT EXISTS named_poster ON named(poster);")
                    .map_err(|e|e.to_string())?;
                *slot = Some(connection);
            }
            work(slot.as_mut().unwrap()).map_err(|e|e.to_string())
        }).await.map_err(|e|e.to_string())?
    }

    pub async fn begin(&self, account: &str) -> Result<i64, String> {
        let account = account.to_owned();
        self.run(move |c| {
            let tx=c.transaction()?;
            tx.execute("INSERT INTO accounts VALUES(?1,1,0) ON CONFLICT(account) DO UPDATE SET issued=issued+1",[&account])?;
            let ticket=tx.query_row("SELECT issued FROM accounts WHERE account=?1",[account],|row|row.get(0))?;
            tx.commit()?; Ok(ticket)
        }).await
    }

    pub async fn reconcile(
        &self,
        account: &str,
        ticket: i64,
        items: Vec<Value>,
        scopes: Vec<(String, Option<String>)>,
    ) -> Result<bool, String> {
        let account = account.to_owned();
        self.run(move |c| {
            let tx = c.transaction()?;
            let applied: i64 = tx.query_row("SELECT applied FROM accounts WHERE account=?1",[&account],|row|row.get(0))?;
            if ticket <= applied { return Ok(false); }
            let mut seen = HashSet::new();
            for item in items {
                let (Some(id),Some(parent),Some(name)) = (item["id"].as_str(),item["parentCid"].as_str(),item["name"].as_str()) else { return Err(rusqlite::Error::InvalidQuery) };
                if id.is_empty() || name.is_empty() || seen.contains(id) { return Err(rusqlite::Error::InvalidQuery); }
                seen.insert(id.to_owned());
                tx.execute("INSERT INTO items VALUES(?1,?2,?3,?4,?5,NULL,NULL) ON CONFLICT(account,item) DO UPDATE SET
                    parent=excluded.parent,name=excluded.name,
                    revision=CASE WHEN items.name=excluded.name THEN items.revision ELSE excluded.revision END,
                    previous=CASE WHEN items.name=excluded.name THEN items.previous ELSE COALESCE(items.poster,items.previous) END,
                    poster=CASE WHEN items.name=excluded.name THEN items.poster ELSE NULL END",
                    params![account,id,parent,name,super::cloud::session::random_uuid()])?;
            }
            let changed: HashSet<String> = scopes.iter().map(|(role,_)|role.clone()).collect();
            let old: Vec<(String,String)> = tx.prepare("SELECT role,parent FROM scopes WHERE account=?1")?.query_map([&account],|row|Ok((row.get(0)?,row.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            let untouched: HashSet<String> = old.iter().filter(|(role,_)|!changed.contains(role)).map(|(_,parent)|parent.clone()).collect();
            let mut complete: HashSet<String> = old.into_iter().filter(|(role,_)|changed.contains(role)).map(|(_,parent)|parent).collect();
            for (role,parent) in scopes {
                tx.execute("DELETE FROM scopes WHERE account=?1 AND role=?2",params![account,role])?;
                if let Some(parent) = parent {
                    complete.insert(parent.clone());
                    tx.execute("INSERT INTO scopes VALUES(?1,?2,?3)",params![account,role,parent])?;
                }
            }
            let rows: Vec<(String,String)> = tx.prepare("SELECT item,parent FROM items WHERE account=?1")?.query_map([&account],|row|Ok((row.get(0)?,row.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            for (id,parent) in rows {
                if complete.contains(&parent) && !untouched.contains(&parent) && !seen.contains(&id) {
                    tx.execute("DELETE FROM items WHERE account=?1 AND item=?2",params![account,id])?;
                }
            }
            prune(&tx)?;
            tx.execute("UPDATE accounts SET applied=?2 WHERE account=?1",params![account,ticket])?;
            tx.commit()?;
            Ok(true)
        }).await
    }

    pub async fn stats(&self, account: &str) -> Result<HashMap<String, Stats>, String> {
        let account = account.to_owned();
        self.run(move |c| {
            c.prepare("SELECT item,size,mbps FROM stats WHERE account=?1")?
                .query_map([account], |row| {
                    Ok((
                        row.get(0)?,
                        Stats {
                            size: row.get(1)?,
                            mbps: row.get(2)?,
                        },
                    ))
                })?
                .collect()
        })
        .await
    }
    pub async fn stat(&self, account: &str, item: &str) -> Result<Stats, String> {
        let (account, item) = (account.to_owned(), item.to_owned());
        self.run(move |c| {
            Ok(c.query_row(
                "SELECT size,mbps FROM stats WHERE account=?1 AND item=?2",
                params![account, item],
                |row| {
                    Ok(Stats {
                        size: row.get(0)?,
                        mbps: row.get(1)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
        })
        .await
    }
    pub async fn keep_stat(
        &self,
        account: &str,
        item: &str,
        stat: Stat,
        value: f64,
    ) -> Result<(), String> {
        if !value.is_finite() || value < 0.0 {
            return Ok(());
        }
        let (account, item) = (account.to_owned(), item.to_owned());
        let sql = match stat {
            Stat::Size => "INSERT INTO stats(account,item,size) SELECT ?1,?2,?3 WHERE EXISTS(SELECT 1 FROM items WHERE account=?1 AND item=?2) ON CONFLICT(account,item) DO UPDATE SET size=excluded.size",
            Stat::Mbps => "INSERT INTO stats(account,item,mbps) SELECT ?1,?2,?3 WHERE EXISTS(SELECT 1 FROM items WHERE account=?1 AND item=?2) ON CONFLICT(account,item) DO UPDATE SET mbps=excluded.mbps",
        };
        self.run(move |c| c.execute(sql, params![account, item, value]).map(|_| ()))
            .await
    }

    pub async fn save_listing(
        &self,
        account: &str,
        listing: &Value,
        at: i64,
    ) -> Result<(), String> {
        let (account, body) = (account.to_owned(), listing.to_string());
        self.run(move |c| c.execute("INSERT INTO listings VALUES(?1,?2,?3) ON CONFLICT(account) DO UPDATE SET body=excluded.body,at=excluded.at WHERE excluded.at>=listings.at",params![account,body,at]).map(|_|())).await
    }
    pub async fn save_listing_for_ticket(
        &self,
        account: &str,
        ticket: i64,
        listing: &Value,
        at: i64,
    ) -> Result<bool, String> {
        let (account, body) = (account.to_owned(), listing.to_string());
        self.run(move |c| {
            let tx = c.transaction()?;
            let applied: Option<i64> = tx.query_row("SELECT applied FROM accounts WHERE account=?1", [&account], |row| row.get(0)).optional()?;
            if applied != Some(ticket) {
                return Ok(false);
            }
            tx.execute("INSERT INTO listings VALUES(?1,?2,?3) ON CONFLICT(account) DO UPDATE SET body=excluded.body,at=excluded.at", params![account, body, at])?;
            tx.commit()?;
            Ok(true)
        }).await
    }
    pub async fn listing(&self, account: &str) -> Result<Option<(Value, i64)>, String> {
        let account = account.to_owned();
        let row: Option<(String, i64)> = self
            .run(move |c| {
                c.query_row(
                    "SELECT body,at FROM listings WHERE account=?1",
                    [account],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
            })
            .await?;
        Ok(row.and_then(|(body, at)| {
            serde_json::from_str::<Value>(&body)
                .ok()
                .filter(|value| value["items"].is_array())
                .map(|value| (value, at))
        }))
    }

    pub async fn lease(
        &self,
        account: &str,
        item: &str,
        name: &str,
    ) -> Result<Option<Lease>, String> {
        let (account, item, name) = (account.to_owned(), item.to_owned(), name.to_owned());
        self.run(move |c| {
            c.query_row(
                "SELECT revision,poster FROM items WHERE account=?1 AND item=?2 AND name=?3",
                params![account, item, name],
                |row| {
                    Ok(Lease {
                        account: account.clone(),
                        item: item.clone(),
                        name: name.clone(),
                        revision: row.get(0)?,
                        key: row.get(1)?,
                    })
                },
            )
            .optional()
        })
        .await
    }
    pub async fn hit(&self, lease: &Lease) -> Result<Option<Value>, String> {
        let Some(key) = &lease.key else {
            return Ok(None);
        };
        Ok(self
            .artwork(key)
            .await?
            .map(|art| answer(art.metadata, key)))
    }
    pub async fn artwork(&self, key: &str) -> Result<Option<Artwork>, String> {
        let key = key.to_owned();
        self.run(move |c| {
            let row: Option<(String,Vec<u8>,String,String)> = c.query_row("SELECT metadata,body,mime,digest FROM posters WHERE key=?1 AND length(body)<=?2",params![key,MAX_IMAGE as i64],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
            let valid = row.and_then(|(metadata,body,mime,hash)| {
                if body.is_empty() || !valid_mime(&mime) || hex::encode(Sha256::digest(&body))!=hash { return None; }
                let metadata: Value = serde_json::from_str(&metadata).ok()?;
                if !valid_path(&metadata) { return None; }
                (artwork_key(&metadata).as_deref()==Some(&key)).then(||Artwork {metadata,bytes:Bytes::from(body),mime})
            });
            if valid.is_none() { c.execute("DELETE FROM posters WHERE key=?1",[key])?; }
            Ok(valid)
        }).await
    }
    pub fn lock(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.0.locks.lock();
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(key).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(key.to_owned(), Arc::downgrade(&lock));
        lock
    }
    pub async fn attach(&self, lease: &Lease, art: Artwork) -> Result<Option<Value>, String> {
        let Some(key) = artwork_key(&art.metadata) else {
            return Ok(None);
        };
        if art.bytes.is_empty()
            || art.bytes.len() > MAX_IMAGE
            || !valid_mime(&art.mime)
            || !valid_path(&art.metadata)
        {
            return Ok(None);
        }
        let lease = lease.clone();
        self.run(move |c| {
            let tx = c.transaction()?;
            let current: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM items WHERE account=?1 AND item=?2 AND name=?3 AND revision=?4)",params![lease.account,lease.item,lease.name,lease.revision],|row|row.get(0))?;
            if !current { return Ok(None); }
            tx.execute("INSERT INTO posters VALUES(?1,?2,?3,?4,?5) ON CONFLICT(key) DO NOTHING",params![key,art.metadata.to_string(),art.bytes.as_ref(),art.mime,hex::encode(Sha256::digest(&art.bytes))])?;
            let stored: String = tx.query_row("SELECT metadata FROM posters WHERE key=?1",[&key],|row|row.get(0))?;
            tx.execute("UPDATE items SET poster=?5,previous=NULL WHERE account=?1 AND item=?2 AND name=?3 AND revision=?4",params![lease.account,lease.item,lease.name,lease.revision,key])?;
            prune(&tx)?; tx.commit()?;
            Ok(Some(answer(serde_json::from_str(&stored).map_err(|_|rusqlite::Error::InvalidQuery)?,&key)))
        }).await
    }
}

fn prune(c: &Connection) -> rusqlite::Result<()> {
    c.execute("DELETE FROM selections WHERE NOT EXISTS(SELECT 1 FROM items WHERE items.account=selections.account AND items.item=selections.item AND items.revision=selections.revision)",[])?;
    c.execute("DELETE FROM stats WHERE NOT EXISTS(SELECT 1 FROM items WHERE items.account=stats.account AND items.item=stats.item)",[])?;

    c.execute("DELETE FROM posters WHERE NOT EXISTS(SELECT 1 FROM items WHERE poster=posters.key OR previous=posters.key) AND NOT EXISTS(SELECT 1 FROM named WHERE named.poster=posters.key)",[])?;
    Ok(())
}
fn valid_mime(mime: &str) -> bool {
    matches!(mime, "image/jpeg" | "image/png" | "image/webp")
}
fn valid_path(metadata: &Value) -> bool {
    metadata["posterPath"]
        .as_str()
        .is_some_and(|path| crate::re!(r"^/[a-zA-Z0-9_-]+\.(?:jpg|jpeg|png|webp)$").is_match(path))
}
pub(crate) fn artwork_key(metadata: &Value) -> Option<String> {
    let kind = metadata["mediaType"].as_str()?;
    if !matches!(kind, "movie" | "tv") {
        return None;
    }
    let id = metadata["id"]
        .as_u64()
        .filter(|id| *id > 0 && *id < 10_000_000_000)?;
    Some(format!("{kind}/{id}"))
}
fn answer(mut value: Value, key: &str) -> Value {
    value["cloudPosterKey"] = Value::String(key.into());
    value
}

pub(crate) async fn fetch(engine: &Shared, path: &str) -> Result<(Bytes, String), ()> {
    #[cfg(any())]
    let request = engine.ext(TestImages::default).0.lock().clone();
    #[cfg(any())]
    if let Some(request) = request {
        return request(path.to_owned()).await;
    }
    super::discovery::cloud_poster_bytes(engine, path).await
}

#[path = "cloud_poster_saves.rs"]
mod saves;
pub(crate) use saves::{remember as remember_save, save_identity, Chosen, Known};
