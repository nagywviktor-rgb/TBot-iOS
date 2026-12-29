use super::{json_error, Shared};
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use http::StatusCode;
use once_cell::sync::Lazy;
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

pub use super::net::routing::FILMPARSER_SOURCE;

pub static SOURCES: &[SourceSpec] = &[
    SourceSpec { id: "opensubtitles", name: "OpenSubtitles", description: "English subtitles for new 115 saves. An API key is required; an optional account increases the download allowance.", fields: &[
        Field { key: "apiKey", label: "API key", kind: "password", required: true },
        Field { key: "username", label: "Username", kind: "text", required: false },
        Field { key: "password", label: "Password", kind: "password", required: false },
    ] },
    SourceSpec { id: "guangya", name: "Guangyapan", description: "Use your own client ID for cloud sign-in.", fields: &[
        Field { key:"clientID",label:"Client ID",kind:"password",required:true },
    ] },
    SourceSpec { id: "filmparser", name: FILMPARSER_SOURCE, description: "Account used to search Filmparser releases.", fields: &[
        Field { key: "signingKey",label:"Signing key",kind:"password",required:true },
        Field { key: "email", label: "Email", kind: "email", required: true },
        Field { key: "password", label: "Password", kind: "password", required: true },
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
        ("filmparser", "email") => &["FILMPARSER_EMAIL"],
        ("filmparser", "password") => &["FILMPARSER_PASSWORD"],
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

static EMPTY: Value = Value::String(String::new());

pub fn normalize(id: &str, raw: &Value) -> Result<Map<String, Value>, (StatusCode, String)> {
    normalize_fields(id, raw, false)
}

fn normalize_fields(
    id: &str,
    raw: &Value,
    loading: bool,
) -> Result<Map<String, Value>, (StatusCode, String)> {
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
        let required =
            field.required && !(loading && id == "filmparser" && field.key == "signingKey");
        let given = raw
            .get(field.key)
            .or(if required { None } else { Some(&EMPTY) });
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
        if required && value.is_empty() {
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
        let url = url::Url::parse(&host).map_err(|_| {
            invalid("Enter a complete AList address, including http:// or https://.")
        })?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid("Use an HTTP or HTTPS server address without login details, a query, or a fragment."));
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
    let mut loaded = Loaded::default();
    for (id, values) in sources {
        // Desktop exports can omit the separate client key. Keep valid account
        // fields editable, but don't mark the account ready or use it yet.
        match normalize_fields(id, values, true) {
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

pub fn snapshot(engine: &Shared, id: &str) -> Map<String, Value> {
    let Some(source) = spec(id) else {
        return Map::new();
    };
    let configured = |key: &str| {
        env_key(id, key)
            .iter()
            .map(|name| engine.config.secret(name))
            .find(|value| !value.is_empty())
            .unwrap_or_default()
    };
    ensure_loaded(engine);
    let accounts = accounts(engine);
    let store = accounts.store.lock();
    let saved = store.saved.get(id);
    source
        .fields
        .iter()
        .map(|field| {
            let value = saved
                .and_then(|values| values.get(field.key))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| configured(field.key));
            (field.key.to_string(), json!(value))
        })
        .collect()
}

pub fn tmdb_read_token(engine: &Shared) -> String {
    value(engine, "tmdb", "readToken")
}

pub fn alist_configured(engine: &Shared) -> bool {
    ["host", "username", "password"]
        .iter()
        .all(|k| !value(engine, "alist", k).is_empty())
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
    {
        for field in &mut fields {
            if field["type"] == "password" {
                field["stored"] = json!(field["value"] != "");
                field["value"] = json!("");
            }
        }
    }
    json!({ "id": source.id, "name": source.name, "description": source.description, "fields": fields, "configured": configured })
}

type Validator = fn(
    Shared,
    Map<String, Value>,
) -> futures::future::BoxFuture<'static, Result<(), (StatusCode, String)>>;
static VALIDATORS: Lazy<Mutex<HashMap<&'static str, Validator>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

pub fn register_validator(id: &'static str, validator: Validator) {
    VALIDATORS.lock().insert(id, validator);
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
    let validator = VALIDATORS.lock().get(id).copied();
    match validator {
        Some(check) => check(engine.clone(), values.clone()).await,
        None => Ok(()),
    }
}

pub async fn save(engine: &Shared, id: &str, raw: &Value) -> Result<Value, (StatusCode, String)> {
    let accounts = accounts(engine);
    let _guard = accounts.writes.lock().await;
    ensure_loaded(engine);

    if let Some(error) = accounts.store.lock().load_error.clone() {
        return Err((StatusCode::INTERNAL_SERVER_ERROR, error));
    }

    let mut supplied = raw.clone();
    {
        let spec = spec(id).ok_or_else(|| invalid("Unknown source."))?;
        for field in spec.fields.iter().filter(|field| field.kind == "password") {
            if supplied.get(field.key) != Some(&Value::Null) {
                continue;
            }
            for key in ["host", "username", "email"] {
                if spec.fields.iter().any(|f| f.key == key)
                    && !value(engine, id, field.key).is_empty()
                    && supplied.get(key).and_then(Value::as_str)
                        != Some(value(engine, id, key).as_str())
                {
                    return Err(invalid(
                        "Enter the password again for the new server or account.",
                    ));
                }
            }
            supplied[field.key] = json!(value(engine, id, field.key));
        }
    }
    let clear = supplied.as_object().is_some_and(|o| o.is_empty()) && spec(id).is_some();
    let values = if clear {
        Map::new()
    } else {
        normalize(id, &supplied)?
    };
    let different = values
        .iter()
        .any(|(key, v)| v.as_str() != Some(value(engine, id, key).as_str()));
    if different {
        validate(engine, id, &values).await?;
    }
    let mut next = accounts.store.lock().saved.clone();
    next.insert(id.to_string(), values);
    let path = file(engine);
    let temp = path.with_extension("json.tmp");
    let mut sources = accounts.store.lock().preserved.clone();
    sources.remove(id);
    sources.extend(
        next.iter()
            .map(|(k, v)| (k.clone(), Value::Object(v.clone()))),
    );
    let content =
        serde_json::to_string_pretty(&json!({ "version": 1, "sources": sources })).unwrap() + "\n";
    let write_ok = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&temp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&temp, &path)
    })();
    if write_ok.is_err() {
        let _ = std::fs::remove_file(&temp);
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save source credentials. Your previous settings are unchanged.".into(),
        ));
    }
    {
        let mut store = accounts.store.lock();
        store.saved = next;
        store.preserved.remove(id);
    }
    if different {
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
    match save(&engine, id, &values).await {
        Ok(source) => no_store(Json(json!({ "source": source }))),
        Err((status, message)) => no_store(json_error(status, &message)),
    }
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/api/source-credentials", get(list).post(post))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incomplete_import_can_be_edited_but_not_submitted() {
        let entry = json!({"email":"example@example.invalid","password":"example"});
        let loaded = normalize_fields("filmparser", &entry, true).unwrap();
        assert_eq!(loaded["signingKey"], "");
        assert_eq!(loaded["email"], entry["email"]);
        assert!(normalize("filmparser", &entry).is_err());
        assert!(normalize_fields("filmparser", &json!({"email":"a"}), true).is_err());
    }
}
