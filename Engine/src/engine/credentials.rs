use super::{json_error, Shared};
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use http::StatusCode;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::sync::broadcast;

pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: &'static str,
    pub required: bool,
}

pub struct SourceSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub fields: &'static [Field],
}

pub static SOURCES: &[SourceSpec] = &[
    SourceSpec { id: "opensubtitles", name: "OpenSubtitles", description: "English subtitles for new 115 saves. An API key is required; an optional account increases the download allowance.", fields: &[
        Field { key: "apiKey", label: "API key", kind: "password", required: true },
        Field { key: "username", label: "Username", kind: "text", required: false },
        Field { key: "password", label: "Password", kind: "password", required: false },
    ] },
    SourceSpec { id: "guangya", name: "Guangyapan", description: "Use your own client ID for cloud sign-in.", fields: &[
        Field { key:"clientID",label:"Client ID",kind:"password",required:true },
    ] },
    SourceSpec { id: "mini4k", name: "Mini4K", description: "Account used to access Mini4K releases.", fields: &[
        Field { key: "username", label: "Username", kind: "text", required: true },
        Field { key: "password", label: "Password", kind: "password", required: true },
    ] },
    SourceSpec { id: "alist", name: "AList", description: "Your AList server and account.", fields: &[
        Field { key: "host", label: "Server address", kind: "url", required: true },
        Field { key: "username", label: "Username", kind: "text", required: true },
        Field { key: "password", label: "Password", kind: "password", required: true },
    ] },
    SourceSpec { id: "torrentclaw", name: "Torrent Claw (Free)", description: "API key for your Torrent Claw account.", fields: &[
        Field { key: "apiKey", label: "API key", kind: "password", required: true },
    ] },
    SourceSpec { id: "bitsearch", name: "BitSearch API", description: "Optional API key. Leave empty to use public access.", fields: &[
        Field { key: "apiKey", label: "API key", kind: "password", required: false },
    ] },
    SourceSpec { id: "tmdb", name: "TMDB", description: "Discovery, posters, and title suggestions.", fields: &[
        Field { key: "readToken", label: "TMDB read token", kind: "password", required: true },
    ] },
];

fn env_key(id: &str, key: &str) -> &'static [&'static str] {
    match (id, key) {
        ("opensubtitles", "apiKey") => &["OPENSUBTITLES_API_KEY"],
        ("opensubtitles", "username") => &["OPENSUBTITLES_USERNAME"],
        ("opensubtitles", "password") => &["OPENSUBTITLES_PASSWORD"],
        ("mini4k", "username") => &["MINI4K_USERNAME"],
        ("mini4k", "password") => &["MINI4K_PASSWORD"],
        ("alist", "host") => &["ALIST_HOST"],
        ("alist", "username") => &["ALIST_USERNAME"],
        ("alist", "password") => &["ALIST_PASSWORD"],
        ("torrentclaw", "apiKey") => &["TORRENTCLAW_API_KEY"],
        ("bitsearch", "apiKey") => &["SOLIDTORRENTS_API_KEY", "BITSEARCH_API_KEY"],
        ("tmdb", "readToken") => &["TMDB_READ_TOKEN"],
        _ => &[],
    }
}

#[derive(Default)]
struct Store {
    alist_generation: String,
    guangya_generation: String,
    loaded: bool,
    load_error: Option<String>,
    saved: HashMap<String, Map<String, Value>>,
    preserved: Map<String, Value>,
}

struct Accounts {
    store: Mutex<Store>,
    writes: tokio::sync::Mutex<()>,
    changes: broadcast::Sender<String>,
}

impl Default for Accounts {
    fn default() -> Self {
        Self {
            store: Mutex::new(Store::default()),
            writes: tokio::sync::Mutex::new(()),
            changes: broadcast::channel(16).0,
        }
    }
}

fn accounts(engine: &Shared) -> std::sync::Arc<Accounts> {
    engine.ext(Accounts::default)
}

fn file(engine: &Shared) -> PathBuf {
    engine.paths.engine.join("source-credentials.json")
}

fn invalid(message: impl Into<String>) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, message.into())
}

fn spec(id: &str) -> Option<&'static SourceSpec> {
    SOURCES.iter().find(|s| s.id == id)
}

pub(crate) fn valid_alist_server(host: &str) -> bool {
    let Some((scheme, rest)) = host.split_once("://") else {
        return false;
    };
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        || rest.starts_with('/')
        || host.contains('\\')
        || host.chars().any(char::is_whitespace)
    {
        return false;
    }
    url::Url::parse(host).is_ok_and(|url| {
        url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

static EMPTY: Value = Value::String(String::new());

pub fn normalize(id: &str, raw: &Value) -> Result<Map<String, Value>, (StatusCode, String)> {
    let source = spec(id).ok_or_else(|| invalid("Unknown source or invalid credentials."))?;
    let raw = raw
        .as_object()
        .ok_or_else(|| invalid("Unknown source or invalid credentials."))?;
    if raw
        .keys()
        .any(|key| !source.fields.iter().any(|f| f.key == key))
    {
        return Err(invalid("Unknown credential field."));
    }
    let mut values = Map::new();
    for field in source.fields {
        let given = raw
            .get(field.key)
            .or(if field.required { None } else { Some(&EMPTY) });
        let value = given
            .and_then(Value::as_str)
            .filter(|v| v.len() <= 8192 && !v.contains(['\0', '\r', '\n']));
        let Some(value) = value else {
            return Err(invalid(format!("{} is invalid.", field.label)));
        };
        let value = if field.key == "password" {
            value.to_string()
        } else {
            value.trim().to_string()
        };
        if field.required && value.is_empty() {
            return Err(invalid(format!("{} is required.", field.label)));
        }
        values.insert(field.key.into(), Value::String(value));
    }
    if id == "opensubtitles"
        && values["username"].as_str().unwrap_or("").is_empty()
            != values["password"].as_str().unwrap_or("").is_empty()
    {
        return Err(invalid(
            "Enter both an OpenSubtitles username and password, or leave both empty.",
        ));
    }
    if id == "alist" {
        let host = values["host"].as_str().unwrap_or("").to_string();
        if !valid_alist_server(&host) {
            return Err(invalid("Enter an AList address starting with https:// or http:// without login details, a query, or a fragment."));
        }
        values.insert(
            "host".into(),
            Value::String(host.trim_end_matches('/').to_string()),
        );
    }
    Ok(values)
}

const UNREADABLE: &str =
    "Saved source credentials could not be read. Check the local source-credentials.json file.";

#[derive(Default)]
struct Loaded {
    alist_generation: Option<String>,
    guangya_generation: String,
    saved: HashMap<String, Map<String, Value>>,
    preserved: Map<String, Value>,
    error: Option<String>,
}

fn load(path: &std::path::Path) -> Loaded {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Loaded::default(),
        Err(_) => {
            return Loaded {
                error: Some(UNREADABLE.into()),
                ..Loaded::default()
            }
        }
    };
    let data = serde_json::from_str::<Value>(&text)
        .ok()
        .filter(|data| data.get("version") == Some(&json!(1)));
    let Some(sources) = data
        .as_ref()
        .and_then(|data| data.get("sources"))
        .and_then(Value::as_object)
    else {
        return Loaded {
            error: Some(UNREADABLE.into()),
            ..Loaded::default()
        };
    };
    let mut loaded = Loaded {
        guangya_generation: data
            .as_ref()
            .and_then(|v| v["guangyaGeneration"].as_str())
            .unwrap_or_default()
            .to_owned(),
        alist_generation: data
            .as_ref()
            .and_then(|v| v["alistGeneration"].as_str())
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_owned),
        ..Loaded::default()
    };
    for (id, values) in sources {
        match normalize(id, values) {
            Ok(values) => {
                loaded.saved.insert(id.clone(), values);
            }
            Err(_) => {
                crate::log::log(format!(
                    "[Credentials] Skipped saved entry {id:?}: this build does not accept it."
                ));
                loaded.preserved.insert(id.clone(), values.clone());
            }
        }
    }
    loaded
}

fn ensure_loaded(engine: &Shared) {
    let accounts = accounts(engine);
    let mut store = accounts.store.lock();
    if store.loaded {
        return;
    }
    let loaded = load(&file(engine));
    store.loaded = loaded.error.is_none();
    store.load_error = loaded.error;
    store.guangya_generation = loaded.guangya_generation;
    store.alist_generation = loaded.alist_generation.unwrap_or_else(generation);
    store.saved = loaded.saved;
    store.preserved = loaded.preserved;
}

pub fn value(engine: &Shared, id: &str, key: &str) -> String {
    ensure_loaded(engine);
    if let Some(saved) = accounts(engine)
        .store
        .lock()
        .saved
        .get(id)
        .and_then(|values| values.get(key))
        .and_then(Value::as_str)
    {
        return saved.to_string();
    }
    for name in env_key(id, key) {
        let v = engine.config.secret(name);
        if !v.is_empty() {
            return v;
        }
    }
    String::new()
}

fn generation() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

fn effective(
    engine: &Shared,
    source: &SourceSpec,
    saved: Option<&Map<String, Value>>,
) -> Map<String, Value> {
    source
        .fields
        .iter()
        .map(|field| {
            let value = saved
                .and_then(|v| v.get(field.key))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    env_key(source.id, field.key)
                        .iter()
                        .map(|k| engine.config.secret(k))
                        .find(|v| !v.is_empty())
                        .unwrap_or_default()
                });
            (field.key.to_string(), json!(value))
        })
        .collect()
}

pub fn snapshot(engine: &Shared, id: &str) -> Map<String, Value> {
    let Some(source) = spec(id) else {
        return Map::new();
    };
    ensure_loaded(engine);
    let accounts = accounts(engine);
    let store = accounts.store.lock();
    effective(engine, source, store.saved.get(id))
}

// The opaque key contains no password. Rotate it even when a previously used
// account is added back after a clear. The key and credentials are one snapshot.
pub fn alist_snapshot(engine: &Shared) -> (Map<String, Value>, String) {
    use sha2::{Digest, Sha256};
    ensure_loaded(engine);
    let accounts = accounts(engine);
    let store = accounts.store.lock();
    let values = effective(engine, spec("alist").unwrap(), store.saved.get("alist"));
    let scope = if ["host", "username", "password"]
        .iter()
        .any(|k| values[*k] == "")
    {
        String::new()
    } else {
        hex::encode(Sha256::digest(
            format!(
                "{}\0{}\0{}",
                values["host"], values["username"], store.alist_generation
            )
            .as_bytes(),
        ))
    };
    (values, scope)
}

pub(super) fn guangya_client(engine: &Shared) -> (String, String) {
    ensure_loaded(engine);
    let accounts = accounts(engine);
    let store = accounts.store.lock();
    let values = effective(engine, spec("guangya").unwrap(), store.saved.get("guangya"));
    (
        values["clientID"].as_str().unwrap_or_default().to_owned(),
        store.guangya_generation.clone(),
    )
}

pub fn alist_scope(engine: &Shared) -> String {
    alist_snapshot(engine).1
}

pub fn tmdb_read_token(engine: &Shared) -> String {
    value(engine, "tmdb", "readToken")
}

pub fn subscribe(engine: &Shared) -> broadcast::Receiver<String> {
    accounts(engine).changes.subscribe()
}

fn describe(engine: &Shared, source: &SourceSpec) -> Value {
    let mut fields: Vec<Value> = source
        .fields
        .iter()
        .map(|f| json!({ "key": f.key, "label": f.label, "type": f.kind, "required": f.required, "value": value(engine, source.id, f.key) }))
        .collect();
    let configured = fields
        .iter()
        .all(|f| f["required"] == json!(false) || f["value"] != json!(""))
        && fields.iter().any(|f| f["value"] != json!(""));
    // Keep saved values populated so Settings always displays credentials in plain text on-device.
    for field in &mut fields {
        if field["type"] == "password" {
            field["stored"] = json!(field["value"] != "");
        }
    }
    json!({ "id": source.id, "name": source.name, "description": source.description, "fields": fields, "configured": configured })
}

async fn validate(
    engine: &Shared,
    id: &str,
    values: &Map<String, Value>,
) -> Result<(), (StatusCode, String)> {
    if id == "opensubtitles" {
        return super::subtitles::validate_account(engine, values)
            .await
            .map_err(invalid);
    }
    if id == "tmdb" {
        let token = values
            .get("readToken")
            .and_then(Value::as_str)
            .unwrap_or("");
        let url = url::Url::parse(&super::tmdb::api_url(engine, "/configuration")).unwrap();
        let failure = || {
            invalid(
                "Could not verify the TMDB token. Check the token and connection, then try again.",
            )
        };
        let client = engine.net.client(&url, None).await.map_err(|_| failure())?;
        let response = client
            .get(url)
            .bearer_auth(token)
            .timeout(std::time::Duration::from_secs(8))
            .send()
            .await
            .map_err(|_| failure())?;
        return if response.status().is_success() {
            Ok(())
        } else {
            Err(failure())
        };
    }
    Ok(())
}

pub async fn save(engine: &Shared, id: &str, raw: &Value) -> Result<Value, (StatusCode, String)> {
    save_confirmed(engine, id, raw, false).await
}

async fn save_confirmed(
    engine: &Shared,
    id: &str,
    raw: &Value,
    reconfirmed: bool,
) -> Result<Value, (StatusCode, String)> {
    let accounts = accounts(engine);
    let _guard = accounts.writes.lock().await;
    ensure_loaded(engine);

    if let Some(error) = accounts.store.lock().load_error.clone() {
        return Err((StatusCode::INTERNAL_SERVER_ERROR, error));
    }

    let source = spec(id).ok_or_else(|| invalid("Unknown source."))?;
    let previous = snapshot(engine, id);
    let raw = raw
        .as_object()
        .ok_or_else(|| invalid("Invalid credential fields."))?;
    let clear = raw.is_empty();
    let values = if clear {
        Map::new()
    } else {
        let mut supplied = previous.clone();
        for (k, v) in raw {
            if v.is_null()
                && source
                    .fields
                    .iter()
                    .any(|field| field.key == k && field.kind == "password")
            {
                continue;
            }
            supplied.insert(k.clone(), v.clone());
        }
        let values = normalize(id, &Value::Object(supplied))?;
        let changed_identity = ["host", "username", "email"]
            .iter()
            .any(|k| values.get(*k) != previous.get(*k));
        if changed_identity
            && previous
                .get("password")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        {
            let provided = raw.get("password").and_then(Value::as_str);
            if provided.is_none()
                || (id == "alist"
                    && previous.get("password") == values.get("password")
                    && !reconfirmed)
            {
                return Err(invalid(
                    "Confirm the password again for the new server or account.",
                ));
            }
        }
        values
    };
    let next_values = effective(engine, source, (!clear).then_some(&values));
    let different = previous != next_values;
    if different && !clear {
        validate(engine, id, &values).await?;
    }
    let (mut next, mut alist_generation, mut guangya_generation) = {
        let store = accounts.store.lock();
        (
            store.saved.clone(),
            store.alist_generation.clone(),
            store.guangya_generation.clone(),
        )
    };
    let replace_client = id == "guangya" && (different || clear);
    if replace_client {
        guangya_generation = generation();
    }
    if different && id == "alist" {
        alist_generation = generation();
    }
    if clear {
        next.remove(id);
    } else {
        next.insert(id.to_string(), values);
    }
    let path = file(engine);
    let mut sources = accounts.store.lock().preserved.clone();
    sources.remove(id);
    sources.extend(
        next.iter()
            .map(|(k, v)| (k.clone(), Value::Object(v.clone()))),
    );
    let content=serde_json::to_string_pretty(&json!({"version":1,"sources":sources,"alistGeneration":alist_generation,"guangyaGeneration":guangya_generation})).unwrap()+"\n";
    if crate::paths::write_replacing_private(&path, &content).is_err() {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save source credentials. Your previous settings are unchanged.".into(),
        ));
    }
    let publish = || {
        let mut store = accounts.store.lock();
        store.alist_generation = alist_generation;
        store.guangya_generation = guangya_generation;
        store.saved = next;
        store.preserved.remove(id);
    };
    if replace_client {
        super::guangya::guangya(engine).replace_client(publish);
    } else {
        publish();
    }
    if different || replace_client {
        if id == "tmdb" {
            super::breaker::reset(engine);
            super::search::library::translate::reset();
            super::search::tmdb::reset();
        }
        if id == "alist" {
            super::search::live::invalidate_private(engine);
        }
        if id == "mini4k" {
            super::search::sources::mini4k::clear_session(engine)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        }
        let _ = accounts.changes.send(id.to_string());
    }
    Ok(describe(engine, spec(id).unwrap()))
}

fn no_store(response: impl IntoResponse) -> Response {
    let mut response = response.into_response();
    response.headers_mut().insert(
        http::header::CACHE_CONTROL,
        http::HeaderValue::from_static("no-store"),
    );
    response
}

async fn list(State(engine): State<Shared>) -> Response {
    ensure_loaded(&engine);
    if let Some(error) = accounts(&engine).store.lock().load_error.clone() {
        return no_store(json_error(StatusCode::INTERNAL_SERVER_ERROR, &error));
    }
    let sources: Vec<Value> = SOURCES.iter().map(|s| describe(&engine, s)).collect();
    no_store(Json(json!({ "sources": sources })))
}

async fn post(State(engine): State<Shared>, Json(body): Json<Value>) -> Response {
    let id = body.get("source").and_then(Value::as_str).unwrap_or("");
    let values = body.get("values").cloned().unwrap_or(Value::Null);
    match save_confirmed(&engine, id, &values, body["confirmPassword"] == true).await {
        Ok(source) => no_store(Json(json!({ "source": source }))),
        Err((status, message)) => no_store(json_error(status, &message)),
    }
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/api/source-credentials", get(list).post(post))
}
