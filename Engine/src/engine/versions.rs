use super::Shared;
use axum::{
    extract::{DefaultBodyLimit, RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc};

const MAX_BODY: usize = 16 * 1024 * 1024;
const MAX_ROWS: usize = 20_000;
const MAX_LISTS: usize = 5_000;
const MAX_TITLES: usize = 500;

#[derive(Clone)]
pub(crate) struct Store(Arc<Inner>);
struct Inner {
    path: PathBuf,
    connection: Mutex<Option<Connection>>,
}

pub(crate) fn store(engine: &Shared) -> Store {
    engine
        .ext(|| Store::new(engine.paths.engine.join("release-versions.db")))
        .as_ref()
        .clone()
}

pub(crate) fn valid_key(key: &str) -> bool {
    crate::re!(r"^(?:movie|tv)/[1-9][0-9]{0,9}$").is_match(key)
}

impl Store {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self(Arc::new(Inner {
            path,
            connection: Mutex::new(None),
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
                let connection = Connection::open(&owned.0.path).map_err(|e| e.to_string())?;
                connection.busy_timeout(std::time::Duration::from_secs(2)).map_err(|e| e.to_string())?;
                connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
                    CREATE TABLE IF NOT EXISTS titles(key TEXT PRIMARY KEY,title TEXT NOT NULL,year TEXT NOT NULL,updated INTEGER NOT NULL,record TEXT NOT NULL);")
                    .map_err(|e| e.to_string())?;
                *slot = Some(connection);
            }
            work(slot.as_mut().unwrap()).map_err(|e| e.to_string())
        }).await.map_err(|e| e.to_string())?
    }

    pub async fn put(&self, record: Value, updated: i64) -> Result<(), String> {
        let key = record["key"].as_str().unwrap_or_default().to_owned();
        let title = record["title"].as_str().unwrap_or_default().to_owned();
        let year = record["year"].as_str().unwrap_or_default().to_owned();
        let text = record.to_string();
        self.run(move |c| {
            c.execute("INSERT INTO titles VALUES(?1,?2,?3,?4,?5) ON CONFLICT(key) DO UPDATE SET title=excluded.title,year=excluded.year,updated=excluded.updated,record=excluded.record",
                params![key, title, year, updated, text])?;
            c.execute("DELETE FROM titles WHERE key NOT IN (SELECT key FROM titles ORDER BY updated DESC LIMIT ?1)", params![MAX_TITLES as i64])?;
            Ok(())
        }).await
    }

    pub async fn get(&self, key: &str) -> Result<Option<(Value, i64)>, String> {
        let key = key.to_owned();
        let found: Option<(String, i64)> = self
            .run(move |c| {
                c.query_row(
                    "SELECT record,updated FROM titles WHERE key=?1",
                    [key],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
            })
            .await?;
        Ok(found.and_then(|(text, updated)| {
            serde_json::from_str(&text)
                .ok()
                .map(|value| (value, updated))
        }))
    }
}

pub(crate) fn validate(record: &Value) -> Result<(), &'static str> {
    let key = record["key"].as_str().unwrap_or_default();
    if !valid_key(key) {
        return Err("A movie or show ID is required.");
    }
    let media = record["mediaType"].as_str().unwrap_or_default();
    if !key.starts_with(&format!("{media}/")) {
        return Err("The media type does not match the ID.");
    }
    let rows = record["rows"].as_array().ok_or("Releases are required.")?;
    let lists = record["lists"].as_array().ok_or("Lists are required.")?;
    if rows.is_empty() || lists.is_empty() || rows.len() > MAX_ROWS || lists.len() > MAX_LISTS {
        return Err("The lists are empty or too large.");
    }
    if rows.iter().any(|row| !row.is_object()) {
        return Err("Each release must be an object.");
    }
    for list in lists {
        if !list["key"]
            .as_str()
            .is_some_and(|key| !key.is_empty() && key.len() <= 32)
        {
            return Err("Each list needs a key.");
        }
        let entries = list["rows"].as_array().ok_or("Each list needs releases.")?;
        if entries.is_empty()
            || entries.len() > 50
            || entries
                .iter()
                .any(|at| at.as_u64().is_none_or(|at| at as usize >= rows.len()))
        {
            return Err("A list names a release that is missing.");
        }
    }
    Ok(())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

async fn get_versions(State(engine): State<Shared>, RawQuery(raw): RawQuery) -> Response {
    let query = super::tmdb::Query::parse(raw.as_deref());
    let key = query.single("key").unwrap_or_default();
    if !valid_key(&key) {
        return super::json_error(StatusCode::BAD_REQUEST, "A movie or show ID is required.");
    }
    match store(&engine).get(&key).await {
        Ok(Some((mut record, updated))) => {
            record["updatedAt"] = json!(updated);
            Json(json!({"ok":true,"record":record})).into_response()
        }
        Ok(None) => Json(json!({"ok":true,"record":null})).into_response(),
        Err(error) => super::json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Saved versions could not be read: {error}"),
        ),
    }
}

async fn post_versions(State(engine): State<Shared>, Json(record): Json<Value>) -> Response {
    if let Err(message) = validate(&record) {
        return super::json_error(StatusCode::BAD_REQUEST, message);
    }
    match store(&engine).put(record, now_ms()).await {
        Ok(()) => Json(json!({"ok":true})).into_response(),
        Err(error) => super::json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Versions could not be saved: {error}"),
        ),
    }
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/versions", get(get_versions).post(post_versions))
        .layer(DefaultBodyLimit::max(MAX_BODY))
}
