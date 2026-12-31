use crate::log::{elapsed_ms, log};
use parking_lot::{Condvar, Mutex};
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Map, Value};
use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::watch;

pub type DbResult<T> = Result<T, String>;

const READERS: usize = 4;

#[derive(Default)]
struct WorkState {
    next_ticket: u64,
    serving: u64,
    completed: BTreeSet<u64>,
    opening: usize,
    writes: usize,
    reads: usize,
    closing: bool,
    #[cfg(test)]
    closed: bool,
}
struct OpenGuard(Arc<Db>);
impl Drop for OpenGuard {
    fn drop(&mut self) {
        let mut work = self.0.work.lock();
        work.opening -= 1;
        drop(work);
        self.0.work_changed.notify_all();
        self.0.work_ready.notify_waiters();
    }
}
thread_local! { static ACTIVE_DATABASE: Cell<usize> = const { Cell::new(0) }; }
struct WorkThreadScope(usize);
impl WorkThreadScope {
    fn enter(db: &Db) -> Self {
        Self(ACTIVE_DATABASE.with(|active| active.replace(db as *const Db as usize)))
    }
}
impl Drop for WorkThreadScope {
    fn drop(&mut self) {
        ACTIVE_DATABASE.with(|active| active.set(self.0));
    }
}
struct Admission {
    db: Arc<Db>,
    ticket: Option<u64>,
}
impl Drop for Admission {
    fn drop(&mut self) {
        let mut work = self.db.work.lock();
        if let Some(ticket) = self.ticket {
            work.writes -= 1;
            work.completed.insert(ticket);
            loop {
                let serving = work.serving;
                if !work.completed.remove(&serving) {
                    break;
                }
                work.serving += 1;
            }
        } else {
            work.reads -= 1;
        }
        drop(work);
        self.db.work_changed.notify_all();
        self.db.work_ready.notify_waiters();
    }
}

pub struct Db {
    path: PathBuf,
    read_only: bool,
    writer: Mutex<Option<Connection>>,
    readers: Mutex<Vec<Connection>>,
    state: watch::Sender<State>,
    work: Mutex<WorkState>,
    work_changed: Condvar,
    work_ready: tokio::sync::Notify,
    pub cjk_fts_ready: std::sync::atomic::AtomicBool,
    alt_magnets: std::sync::atomic::AtomicBool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Opening,
    Ready,
    Failed(String),
    Closed,
}

fn open_connection(path: &PathBuf, read_only: bool) -> rusqlite::Result<Connection> {
    let flags = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI
    };
    let connection = Connection::open_with_flags(path, flags)?;
    connection.busy_timeout(std::time::Duration::from_millis(30_000))?;
    connection.set_prepared_statement_cache_capacity(256);
    if !read_only {
        connection.pragma_update(None, "journal_mode", "WAL")?;
    }

    connection.pragma_update(None, "foreign_keys", true)?;
    if !connection.pragma_query_value(None, "foreign_keys", |row| row.get::<_, bool>(0))? {
        return Err(rusqlite::Error::InvalidQuery);
    }
    connection.pragma_update(None, "recursive_triggers", "ON")?;
    Ok(connection)
}

fn open_index_connection(path: &PathBuf) -> rusqlite::Result<Connection> {
    if !path.is_absolute() {
        return Err(rusqlite::Error::InvalidPath(path.clone()));
    }
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(std::time::Duration::from_millis(30_000))?;
    connection.set_prepared_statement_cache_capacity(256);
    connection.pragma_update(None, "query_only", "ON")?;
    Ok(connection)
}

pub fn to_sql(value: &Value) -> SqlValue {
    match value {
        Value::Null => SqlValue::Null,
        Value::Bool(b) => SqlValue::Integer(*b as i64),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                SqlValue::Integer(i)
            } else {
                SqlValue::Real(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => SqlValue::Text(s.clone()),
        other => SqlValue::Text(other.to_string()),
    }
}

pub fn from_sql(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::Array(b.iter().map(|x| json!(x)).collect()),
    }
}

pub fn query_rows(
    connection: &Connection,
    sql: &str,
    params: &[Value],
) -> rusqlite::Result<Vec<Map<String, Value>>> {
    let mut statement = connection.prepare_cached(sql)?;
    let names: Vec<String> = statement
        .column_names()
        .iter()
        .map(|s| s.to_string())
        .collect();
    let params: Vec<SqlValue> = params.iter().map(to_sql).collect();
    let mut rows = statement.query(rusqlite::params_from_iter(params.iter()))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut object = Map::with_capacity(names.len());
        for (index, name) in names.iter().enumerate() {
            object.insert(name.clone(), from_sql(row.get_ref(index)?));
        }
        out.push(object);
    }
    Ok(out)
}

pub fn execute(
    connection: &Connection,
    sql: &str,
    params: &[Value],
) -> rusqlite::Result<(i64, usize)> {
    let params: Vec<SqlValue> = params.iter().map(to_sql).collect();
    let changes = connection
        .prepare_cached(sql)?
        .execute(rusqlite::params_from_iter(params.iter()))?;
    Ok((connection.last_insert_rowid(), changes))
}

fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl Db {
    pub fn new(path: PathBuf) -> Arc<Self> {
        Self::with_access(path, false)
    }

    #[cfg(test)]
    pub fn new_read_only(path: PathBuf) -> Arc<Self> {
        Self::with_access(path, true)
    }

    fn with_access(path: PathBuf, read_only: bool) -> Arc<Self> {
        let (state, _) = watch::channel(State::Opening);
        Arc::new(Db {
            path,
            read_only,
            writer: Mutex::new(None),
            readers: Mutex::new(Vec::new()),
            state,
            work: Mutex::new(WorkState::default()),
            work_changed: Condvar::new(),
            work_ready: tokio::sync::Notify::new(),
            cjk_fts_ready: std::sync::atomic::AtomicBool::new(false),
            alt_magnets: std::sync::atomic::AtomicBool::new(false),
        })
    }

    pub fn open_in_background(self: &Arc<Self>) {
        {
            let mut work = self.work.lock();
            if work.closing {
                return;
            }
            work.opening += 1;
        }
        let guard = OpenGuard(self.clone());
        let this = self.clone();
        std::thread::Builder::new()
            .name("tbot-db-open".into())
            .spawn(move || {
                let _opening = guard;
                let started = Instant::now();
                match this.open_and_prepare() {
                    Ok(()) => {
                        log(format!(
                            "[Startup] Database ready in {}ms ({}ms after start).",
                            started.elapsed().as_millis(),
                            elapsed_ms()
                        ));
                        let opened = this.state.send_if_modified(|state| {
                            if *state != State::Opening {
                                return false;
                            }
                            *state = State::Ready;
                            true
                        });
                        if !opened {
                            return;
                        }
                        if this.read_only {
                            return;
                        }
                        let background = this.clone();
                        std::thread::Builder::new()
                            .name("tbot-db-migrate".into())
                            .spawn(move || background.background_migrations())
                            .ok();
                    }
                    Err(message) => {
                        if *this.state.borrow() != State::Closed {
                            log(format!("Failed to initialize database: {message}"));
                        }
                        this.state.send_if_modified(|state| {
                            if *state == State::Closed {
                                return false;
                            }
                            *state = State::Failed(message.clone());
                            true
                        });
                    }
                }
            })
            .expect("database thread");
    }

    pub async fn ready(&self) -> DbResult<()> {
        let mut receiver = self.state.subscribe();
        loop {
            match receiver.borrow_and_update().clone() {
                State::Ready => return Ok(()),
                State::Failed(message) => {
                    return Err(format!("The local library could not be opened: {message}"))
                }
                State::Opening => {}
                State::Closed => return Err("The local library is closing.".into()),
            }
            if receiver.changed().await.is_err() {
                return Err("The local library is closing.".into());
            }
        }
    }

    // Capabilities are tied to this database, and published before ready().
    // Read-only library indexes may predate alternative magnets.
    fn cache_capabilities(&self, connection: &Connection) -> DbResult<()> {
        let available: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='torrent_alt_magnets')",
            [], |row| row.get(0),
        ).map_err(err)?;
        self.alt_magnets
            .store(available, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    pub fn has_alt_magnets(&self) -> bool {
        self.alt_magnets.load(std::sync::atomic::Ordering::Acquire)
    }

    fn open_and_prepare(&self) -> DbResult<()> {
        if self.read_only {
            use rusqlite::OptionalExtension;
            let connection = open_index_connection(&self.path).map_err(err)?;
            self.cache_capabilities(&connection)?;
            let marker: Option<String> = connection
                .query_row(
                    "SELECT value FROM settings WHERE key = 'cjk_fts_built'",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .map_err(err)?;
            let present: bool = connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'torrents_cjk_fts')",
                    [],
                    |r| r.get(0),
                )
                .map_err(err)?;
            self.cjk_fts_ready.store(
                marker.is_some() && present,
                std::sync::atomic::Ordering::SeqCst,
            );
            let mut readers = self.readers.lock();
            if *self.state.borrow() == State::Closed {
                drop(readers);
                let _ = connection.close();
                return Err("The local library is closing.".into());
            }
            readers.push(connection);
            return Ok(());
        }
        let connection = open_connection(&self.path, false).map_err(err)?;
        crate::engine::schema::prepare(&connection, self).map_err(err)?;
        self.cache_capabilities(&connection)?;
        let mut writer = self.writer.lock();
        if *self.state.borrow() == State::Closed {
            drop(writer);
            let _ = connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
            let _ = connection.close();
            return Err("The local library is closing.".into());
        }
        *writer = Some(connection);
        Ok(())
    }

    fn background_migrations(&self) {
        let result =
            self.write_blocking(|connection| crate::engine::schema::background(connection, self));
        if let Err(message) = result {
            log(format!("[Migration Error] {message}"));
        }
    }

    fn write_blocking<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> DbResult<T> {
        if self.read_only {
            return Err("The local index is read-only.".into());
        }
        let mut guard = self.writer.lock();
        let connection = guard.as_mut().ok_or("Database is closing")?;
        f(connection).map_err(err)
    }

    fn read_blocking<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> DbResult<T> {
        if *self.state.borrow() != State::Ready {
            return Err("The local library is closing.".into());
        }
        let pooled = self.readers.lock().pop();
        let connection = match pooled {
            Some(connection) => connection,
            None => if self.read_only {
                open_index_connection(&self.path)
            } else {
                open_connection(&self.path, true)
            }
            .map_err(err)?,
        };
        let result = f(&connection).map_err(err);
        let mut readers = self.readers.lock();
        if *self.state.borrow() == State::Ready && readers.len() < READERS {
            readers.push(connection);
        }
        result
    }

    fn inside_work(&self) -> bool {
        ACTIVE_DATABASE.with(|active| active.get() == self as *const Db as usize)
    }

    fn admit(self: &Arc<Self>, write: bool) -> DbResult<Admission> {
        if write && self.read_only {
            return Err("The local index is read-only.".into());
        }
        if self.inside_work() {
            return Err(
                "Nested database jobs are not supported; use the callback connection directly."
                    .into(),
            );
        }
        let mut work = self.work.lock();
        if work.closing {
            return Err("The local library is closing.".into());
        }
        let ticket = if write {
            let next = work
                .next_ticket
                .checked_add(1)
                .ok_or("Database write queue exhausted")?;
            let ticket = work.next_ticket;
            work.next_ticket = next;
            work.writes += 1;
            Some(ticket)
        } else {
            work.reads += 1;
            None
        };
        Ok(Admission {
            db: self.clone(),
            ticket,
        })
    }

    async fn wait_work(&self, ready: impl Fn(&WorkState) -> bool) {
        loop {
            let notified = self.work_ready.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let done = {
                let work = self.work.lock();
                ready(&work)
            };
            if done {
                return;
            }
            notified.await;
        }
    }

    pub async fn write<T: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> DbResult<T> {
        self.ready().await?;
        let admission = self.admit(true)?;
        let ticket = admission.ticket.unwrap();
        let this = self.clone();

        tokio::spawn(async move {
            this.wait_work(|work| work.serving == ticket).await;
            tokio::task::spawn_blocking(move || {
                let _admission = admission;
                let _scope = WorkThreadScope::enter(&this);
                this.write_blocking(f)
            })
            .await
            .map_err(err)?
        })
        .await
        .map_err(err)?
    }

    pub async fn read<T: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> DbResult<T> {
        self.ready().await?;
        let admission = self.admit(false)?;
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let _admission = admission;
            let _scope = WorkThreadScope::enter(&this);
            this.read_blocking(f)
        })
        .await
        .map_err(err)?
    }

    pub async fn all(
        self: &Arc<Self>,
        sql: &str,
        params: Vec<Value>,
    ) -> DbResult<Vec<Map<String, Value>>> {
        let sql = sql.to_string();
        self.read(move |c| query_rows(c, &sql, &params)).await
    }

    pub async fn get(
        self: &Arc<Self>,
        sql: &str,
        params: Vec<Value>,
    ) -> DbResult<Option<Map<String, Value>>> {
        Ok(self.all(sql, params).await?.into_iter().next())
    }

    pub async fn run(self: &Arc<Self>, sql: &str, params: Vec<Value>) -> DbResult<(i64, usize)> {
        let sql = sql.to_string();
        self.write(move |c| execute(c, &sql, &params)).await
    }

    pub async fn get_setting(self: &Arc<Self>, key: &str) -> DbResult<Option<String>> {
        let row = self
            .get("SELECT value FROM settings WHERE key = ?", vec![json!(key)])
            .await?;
        Ok(row.and_then(|r| r.get("value").and_then(Value::as_str).map(str::to_string)))
    }

    pub async fn save_setting(self: &Arc<Self>, key: &str, value: &str) -> DbResult<()> {
        self.run(
            "INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            vec![json!(key), json!(value)],
        )
        .await
        .map(|_| ())
    }

    #[cfg(test)]
    fn begin_close(&self) -> DbResult<bool> {
        if self.inside_work() {
            return Err("Cannot close the database from its own work callback; close after the callback returns.".into());
        }
        let mut work = self.work.lock();
        if work.closing {
            return Ok(false);
        }
        work.closing = true;
        self.state.send_replace(State::Closed);
        Ok(true)
    }

    #[cfg(test)]
    fn finish_close(&self) {
        let mut work = self.work.lock();
        while work.opening != 0 || work.writes != 0 || work.reads != 0 {
            self.work_changed.wait(&mut work);
        }
        drop(work);
        self.readers.lock().clear();
        if let Some(connection) = self.writer.lock().take() {
            let _ = connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
            let _ = connection.close();
        }
        self.work.lock().closed = true;
        self.work_changed.notify_all();
        self.work_ready.notify_waiters();
    }

    #[cfg(test)]
    pub async fn close_async(self: &Arc<Self>) -> DbResult<()> {
        let owner = self.begin_close()?;
        let this = self.clone();
        tokio::spawn(async move {
            if owner {
                this.wait_work(|work| work.opening == 0 && work.writes == 0 && work.reads == 0)
                    .await;
                tokio::task::spawn_blocking(move || this.finish_close())
                    .await
                    .map_err(err)?;
            } else {
                this.wait_work(|work| work.closed).await;
            }
            Ok(())
        })
        .await
        .map_err(err)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_only_capability_is_derived_from_each_database() {
        let path = std::env::temp_dir().join(format!(
            "tbot-schema-{:032x}.sqlite",
            rand::random::<u128>()
        ));
        for expected in [false, true] {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY,value TEXT);",
                )
                .unwrap();
            if expected {
                connection
                    .execute_batch("CREATE TABLE torrent_alt_magnets(id INTEGER);")
                    .unwrap();
            }
            drop(connection);
            let db = Db::new_read_only(path.clone());
            db.open_in_background();
            db.ready().await.unwrap();
            assert_eq!(db.has_alt_magnets(), expected);
            assert!(db.save_setting("key", "value").await.is_err());
            db.close_async().await.unwrap();
        }
        std::fs::remove_file(path).unwrap();
    }
}
