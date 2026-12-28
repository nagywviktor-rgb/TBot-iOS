use super::{config, credentials, json_error, jsv, shared, source_averages, Shared};
use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use http::StatusCode;
use serde_json::{json, Map, Value};

pub fn body_json(bytes: &Bytes) -> Value {
    if bytes.is_empty() {
        return json!({});
    }
    serde_json::from_slice(bytes).unwrap_or_else(|_| json!({}))
}

fn server_error(message: impl AsRef<str>) -> Response {
    json_error(StatusCode::INTERNAL_SERVER_ERROR, message.as_ref())
}

fn js_string_or_empty(value: &Value) -> String {
    match value {
        Value::Null | Value::Bool(false) => String::new(),
        Value::Bool(true) => "true".into(),
        Value::Number(n) => {
            if n.as_f64() == Some(0.0) {
                String::new()
            } else {
                n.to_string()
            }
        }
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|v| match v {
                Value::Null => String::new(),
                Value::Bool(false) => "false".into(),
                Value::Number(n) => n.to_string(),
                other => js_string_or_empty(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

async fn get_settings(State(engine): State<Shared>) -> Response {
    Json(json!({
        "alist_host": credentials::value(&engine, "alist", "host"),
        "tmdb_configured": !credentials::tmdb_read_token(&engine).is_empty(),
    }))
    .into_response()
}

async fn post_settings(State(engine): State<Shared>, body: Bytes) -> Response {
    let body = body_json(&body);
    if let Some(raw) = body.get("tmdb_read_token") {
        let token = config::usable_secret(&js_string_or_empty(raw));
        if token.is_empty() {
            return json_error(
                StatusCode::BAD_REQUEST,
                "A TMDb API Read Access Token is required.",
            );
        }
        if let Err((status, message)) =
            credentials::save(&engine, "tmdb", &json!({ "readToken": token })).await
        {
            return json_error(status, &message);
        }
        crate::log::log("[Settings] TMDb read token saved.");
    }
    Json(json!({ "message": "Settings saved.", "tmdb_configured": !credentials::tmdb_read_token(&engine).is_empty() })).into_response()
}

const LIVE_SOURCE_TOGGLE_KEY: &str = "live_source_toggles";

async fn all_source_names() -> Result<Vec<String>, String> {
    let names = shared::call("source-catalog.SOURCE_NAMES", json!([])).await?;
    Ok(names
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default())
}

pub fn normalize_source_toggles(names: &[String], raw: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for name in names {
        out.insert(name.clone(), Value::Bool(true));
    }
    if let Some(raw) = raw.and_then(Value::as_object) {
        for name in names {
            if raw.get(name) == Some(&Value::Bool(false)) {
                out.insert(name.clone(), Value::Bool(false));
            }
        }
    }
    out
}

fn parse_setting(raw: Option<String>) -> Option<Value> {
    raw.filter(|r| !r.is_empty())
        .and_then(|r| serde_json::from_str::<Value>(&r).ok())
}

pub async fn source_toggles(engine: &Shared) -> Result<Map<String, Value>, String> {
    let raw = engine.db.get_setting(LIVE_SOURCE_TOGGLE_KEY).await?;
    let names = all_source_names().await?;
    Ok(normalize_source_toggles(
        &names,
        parse_setting(raw).as_ref(),
    ))
}

async fn get_toggles(State(engine): State<Shared>) -> Response {
    match source_toggles(&engine).await {
        Ok(toggles) => Json(json!({ "toggles": toggles })).into_response(),
        Err(message) => server_error(message),
    }
}

async fn post_toggles(State(engine): State<Shared>, body: Bytes) -> Response {
    let body = body_json(&body);
    let work = async {
        let names = all_source_names().await?;
        let toggles = normalize_source_toggles(&names, body.get("toggles"));
        engine
            .db
            .save_setting(
                LIVE_SOURCE_TOGGLE_KEY,
                &Value::Object(toggles.clone()).to_string(),
            )
            .await?;
        Ok::<_, String>(toggles)
    };
    match work.await {
        Ok(toggles) => Json(json!({ "toggles": toggles })).into_response(),
        Err(message) => server_error(message),
    }
}

async fn get_averages(State(engine): State<Shared>) -> Response {
    let store = source_averages::store(&engine);
    let result = tokio::task::spawn_blocking(move || {
        store.ensure_seeded()?;
        store.payload()
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    match result {
        Ok(payload) => Json(payload).into_response(),
        Err(message) => server_error(message),
    }
}

async fn post_averages(State(engine): State<Shared>, body: Bytes) -> Response {
    let body = body_json(&body);
    let body = if jsv::truthy(Some(&body)) {
        body
    } else {
        json!({})
    };
    let store = source_averages::store(&engine);
    let search_id = body.get("searchId").cloned().unwrap_or(Value::Null);
    let sources = body.get("sources").cloned().unwrap_or(Value::Null);
    let result = tokio::task::spawn_blocking(move || {
        store.ensure_seeded()?;
        store.record_hunt(search_id, sources)
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    match result {
        Ok(payload) => Json(payload).into_response(),
        Err(message) => server_error(message),
    }
}

const UI_PREFS_KEY: &str = "tbot_ui_prefs";

pub fn normalize_ui_prefs(raw: Option<&Value>) -> Value {
    let raw = raw.filter(|v| jsv::truthy(Some(*v)));
    let on = |key: &str| raw.is_none_or(|r| r.get(key) != Some(&Value::Bool(false)));
    json!({
        "showResultSources": on("showResultSources"),
        "showLiveSourceStats": on("showLiveSourceStats"),
        "showResolvedBadge": on("showResolvedBadge"),
        "showUniqueSourceStats": on("showUniqueSourceStats"),

        "recommendedReleases": true,
        "theme": "default",
    })
}

async fn get_ui_prefs(State(engine): State<Shared>) -> Response {
    let work = async {
        let parsed = parse_setting(engine.db.get_setting(UI_PREFS_KEY).await?);
        let prefs = normalize_ui_prefs(parsed.as_ref());

        if let Some(parsed) = parsed.as_ref().filter(|p| jsv::truthy(Some(*p))) {
            if parsed.get("theme") != Some(&prefs["theme"]) {
                engine
                    .db
                    .save_setting(UI_PREFS_KEY, &prefs.to_string())
                    .await?;
            }
        }
        Ok::<_, String>(prefs)
    };
    match work.await {
        Ok(prefs) => Json(json!({ "prefs": prefs })).into_response(),
        Err(message) => server_error(message),
    }
}

async fn post_ui_prefs(State(engine): State<Shared>, body: Bytes) -> Response {
    let body = body_json(&body);
    let prefs = normalize_ui_prefs(body.get("prefs"));
    match engine
        .db
        .save_setting(UI_PREFS_KEY, &prefs.to_string())
        .await
    {
        Ok(()) => Json(json!({ "prefs": prefs })).into_response(),
        Err(message) => server_error(message),
    }
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/settings", get(get_settings).post(post_settings))
        .route(
            "/api/live-source-toggles",
            get(get_toggles).post(post_toggles),
        )
        .route(
            "/api/source-averages",
            get(get_averages).post(post_averages),
        )
        .route("/api/ui-prefs", get(get_ui_prefs).post(post_ui_prefs))
}
