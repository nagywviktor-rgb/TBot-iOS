use super::{guangya, now_ms, Fail, Guangya, DOWNLOADS_FOLDER};
use crate::engine::Shared;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use http::{StatusCode, Uri};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const STALL_AFTER_MS: i64 = 5 * 60 * 1000;
const ACTIVE_STATES: [i64; 3] = [0, 1, 3];
const DONE_STATES: [i64; 2] = [2, 5];
const PRESERVED: &str =
    "Task stopped. Cloud files were preserved; select them in Cloud to move them to Recycle Bin.";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Route {
    AuthStatus,
    Storage,
    QrToken,
    QrStatus,
    YunList,
    FolderSize,
    OfflineAdd,
    OfflineDownloads,
    OfflineRemove,
    OfflineCancel,
    Delete,
    SaveFile,
    SignOut,
}

pub fn routes() -> Router<Shared> {
    fn r(route: Route, method: &str) -> axum::routing::MethodRouter<Shared> {
        let h = move |State(engine): State<Shared>, uri: Uri, body: Bytes| async move {
            let (status, out) = handle(guangya(&engine), route, &uri, body).await;
            respond(status, out)
        };
        let m = if method == "POST" { post(h) } else { get(h) };
        m.fallback(crate::engine::unknown_route)
    }
    Router::new()
        .route("/api/guangya/auth-status", r(Route::AuthStatus, "GET"))
        .route("/api/guangya/storage", r(Route::Storage, "GET"))
        .route("/api/guangya/qr/token", r(Route::QrToken, "GET"))
        .route("/api/guangya/qr/status", r(Route::QrStatus, "GET"))
        .route("/api/guangya/yun-list", r(Route::YunList, "GET"))
        .route("/api/guangya/folder-size", r(Route::FolderSize, "GET"))
        .route("/api/guangya/offline-add", r(Route::OfflineAdd, "POST"))
        .route(
            "/api/guangya/offline-downloads",
            r(Route::OfflineDownloads, "GET"),
        )
        .route(
            "/api/guangya/offline-remove",
            r(Route::OfflineRemove, "POST"),
        )
        .route(
            "/api/guangya/offline-cancel",
            r(Route::OfflineCancel, "POST"),
        )
        .route("/api/guangya/delete", r(Route::Delete, "POST"))
        .route("/api/guangya/save-file", r(Route::SaveFile, "POST"))
        .route("/api/guangya/sign-out", r(Route::SignOut, "POST"))
}

fn respond(status: u16, body: Value) -> Response {
    Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        .header(
            http::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        )
        .body(Body::from(serde_json::to_vec(&body).unwrap_or_default()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn error(status: u16, message: &str) -> (u16, Value) {
    (status, json!({ "error": message }))
}

fn fail(e: Fail) -> (u16, Value) {
    error(e.status, &e.message)
}

fn parse_query(uri: &Uri) -> HashMap<String, String> {
    uri.query()
        .map(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .into_owned()
                .collect()
        })
        .unwrap_or_default()
}

pub async fn handle(g: Arc<Guangya>, route: Route, uri: &Uri, raw: Bytes) -> (u16, Value) {
    let body = if raw.iter().all(u8::is_ascii_whitespace) {
        Value::Object(Map::new())
    } else {
        match serde_json::from_slice::<Value>(&raw) {
            Ok(v @ Value::Object(_)) => v,
            _ => return error(400, "Invalid JSON request body"),
        }
    };
    let query = parse_query(uri);
    let session = g.session();

    if let Some(supplied) = body
        .get("cloudSession")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if Some(supplied) != session.as_deref() {
            return (
                409,
                json!({ "error": "Cloud account changed. Refresh Cloud and confirm again.", "session": session }),
            );
        }
    }
    let (status, mut out) = match route {
        Route::AuthStatus => auth_status(&g).await,
        Route::Storage => storage(&g).await.unwrap_or_else(fail),
        Route::QrToken => qr_token(&g).await.unwrap_or_else(fail),
        Route::QrStatus => qr_status(&g, &query).await.unwrap_or_else(fail),
        Route::YunList => yun_list(&g, &query).await.unwrap_or_else(fail),
        Route::FolderSize => folder_size(&g, &query).await.unwrap_or_else(fail),
        Route::OfflineAdd => offline_add(&g, &body).await.unwrap_or_else(fail),
        Route::OfflineDownloads => offline_downloads(&g).await.unwrap_or_else(fail),
        Route::OfflineRemove => offline_remove(&g, &body).await.unwrap_or_else(fail),
        Route::OfflineCancel => offline_cancel(&g, &body).await.unwrap_or_else(fail),
        Route::Delete => delete(&g, &body).await.unwrap_or_else(fail),
        Route::SaveFile => error(
            400,
            "115 share links can only be saved to 115 Cloud. Switch Cloud to 115 to save this one.",
        ),
        Route::SignOut => {
            g.sign_out();
            (200, json!({ "ok": true }))
        }
    };

    if !matches!(route, Route::QrToken | Route::QrStatus | Route::SignOut) {
        let now = g.session();
        if session.is_some() && now != session {
            return (
                409,
                json!({ "error": "Cloud account changed. Refresh Cloud.", "session": now }),
            );
        }
        if let (Some(session), Some(obj)) = (now, out.as_object_mut()) {
            obj.entry("session").or_insert(json!(session));
            obj.insert("account".into(), json!(session));
        }
    }
    (status, out)
}

async fn assets(g: &Guangya, max_age_ms: i64) -> Result<Value, Fail> {
    let _guard = g.assets_request.lock().await;
    let account = g
        .current_account()
        .ok_or_else(|| Fail::new(401, "Sign in to Guangyapan."))?;
    if let Some((at, who, value)) = g.assets.lock().clone() {
        if who == account && now_ms() - at < max_age_ms {
            return Ok(value);
        }
    }
    let answer = g.call("/assets/v1/get_assets", json!({}), 15000).await?;
    let data = answer.get("data").cloned().unwrap_or(Value::Null);
    *g.assets.lock() = Some((now_ms(), account, data.clone()));
    Ok(data)
}

async fn auth_status(g: &Guangya) -> (u16, Value) {
    if g.token().is_none() {
        return (
            200,
            json!({ "ok": false, "error": "Not signed in to Guangyapan." }),
        );
    }
    match assets(g, 5000).await {
        Ok(_) => (200, json!({ "ok": true, "session": g.session() })),
        Err(e) if e.status == 401 => (200, json!({ "ok": false, "error": e.message })),

        Err(e) => (
            if e.status == 429 { 429 } else { 502 },
            json!({ "ok": false, "error": e.message }),
        ),
    }
}

fn as_bytes(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|n| *n <= 9_007_199_254_740_991)
}

pub fn parse_storage(data: &Value) -> Result<Value, Fail> {
    let invalid = || Fail::new(502, "Guangyapan storage information is unavailable");
    let total = as_bytes(&data["totalSpaceSize"]).ok_or_else(invalid)?;
    let used = as_bytes(&data["usedSpaceSize"]).ok_or_else(invalid)?;
    if total == 0 {
        return Err(invalid());
    }
    Ok(
        json!({ "totalBytes": total, "usedBytes": used, "remainingBytes": total.saturating_sub(used) }),
    )
}

async fn storage(g: &Guangya) -> Result<(u16, Value), Fail> {
    let data = assets(g, 30000).await?;
    Ok((200, json!({ "ok": true, "storage": parse_storage(&data)? })))
}

async fn qr_token(g: &Guangya) -> Result<(u16, Value), Fail> {
    let (url, attempt) = g.device_code().await?;
    let uid = super::random_hex(12);
    let time = attempt.expires_at;
    {
        let mut qr = g.qr.lock();
        let now = now_ms();
        qr.retain(|_, a| a.expires_at > now);
        qr.insert(uid.clone(), attempt);
    }
    Ok((
        200,
        json!({ "ok": true, "qrcodeUrl": url, "uid": uid, "time": time, "sign": "" }),
    ))
}

async fn qr_status(g: &Guangya, q: &HashMap<String, String>) -> Result<(u16, Value), Fail> {
    let uid = q.get("uid").cloned().unwrap_or_default();
    let attempt = {
        let mut qr = g.qr.lock();
        let now = now_ms();
        match qr.get_mut(&uid) {
            None => return Ok((200, json!({ "ok": true, "status": -1 }))),
            Some(a) if a.expires_at <= now => {
                qr.remove(&uid);
                return Ok((200, json!({ "ok": true, "status": -1 })));
            }

            Some(a) if now - a.last_poll < a.interval_ms => {
                return Ok((200, json!({ "ok": true, "status": 0 })))
            }
            Some(a) => {
                a.last_poll = now;
                a.clone()
            }
        }
    };
    match g.poll_device(&attempt.device_code).await {
        Ok(None) => Ok((200, json!({ "ok": true, "status": 0 }))),
        Ok(Some(token)) => {
            g.qr.lock().remove(&uid);
            g.accept(token)?;
            Ok((
                200,
                json!({ "ok": true, "status": 2, "authenticated": true, "session": g.session() }),
            ))
        }
        Err(e) if e.status == 410 => {
            g.qr.lock().remove(&uid);
            Ok((200, json!({ "ok": true, "status": -1 })))
        }
        Err(e) if e.status == 403 => {
            g.qr.lock().remove(&uid);
            Ok((
                200,
                json!({ "ok": true, "status": -2, "msg": "Sign-in was declined. Request a new code." }),
            ))
        }
        Err(e) => Err(e),
    }
}

fn id_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

static SAFE_ID: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").unwrap());

fn safe_id(v: Option<&Value>) -> Result<String, Fail> {
    let id = v.map(id_text).unwrap_or_default();
    if SAFE_ID.is_match(&id) {
        Ok(id)
    } else {
        Err(Fail::new(400, "A valid Guangyapan file ID is required."))
    }
}

async fn list_folder(g: &Guangya, parent: &str, max_pages: usize) -> Result<Vec<Value>, Fail> {
    let mut rows = Vec::new();
    for page in 0..max_pages {
        let answer = g.call("/userres/v1/file/get_file_list", json!({ "parentId": parent, "page": page, "pageSize": 100, "orderBy": 3, "sortType": 1 }), 20000).await?;
        let list = match answer["data"]["list"].as_array() {
            Some(list) => list.clone(),
            None if answer["data"]["total"].as_u64() == Some(0) => Vec::new(),
            None => {
                return Err(Fail::temporary(
                    502,
                    "Guangyapan returned an incomplete file list. Try again shortly.",
                ))
            }
        };
        let total = as_bytes(&answer["data"]["total"]).unwrap_or(0) as usize;
        let count = list.len();
        rows.extend(list);
        if count < 100 || (total > 0 && rows.len() >= total) {
            return Ok(rows);
        }
    }
    Ok(rows)
}

async fn downloads_folder(g: &Guangya) -> Result<String, Fail> {
    resolve_folder(g, true)
        .await?
        .ok_or_else(|| Fail::new(502, "Guangyapan did not create the downloads folder."))
}

async fn resolve_folder(g: &Guangya, create: bool) -> Result<Option<String>, Fail> {
    let account = g
        .current_account()
        .ok_or_else(|| Fail::new(401, "Sign in to Guangyapan."))?;
    let mut slot = g.folder.lock().await;
    if let Some((who, id)) = slot.as_ref() {
        if *who == account {
            return Ok(Some(id.clone()));
        }
    }
    let root = list_folder(g, "", 20).await?;
    let found = root
        .iter()
        .find(|row| {
            row["resType"].as_i64() == Some(2) && row["fileName"].as_str() == Some(DOWNLOADS_FOLDER)
        })
        .map(|row| id_text(&row["fileId"]))
        .filter(|id| !id.is_empty());
    let id = ensure_folder(g, found, create).await?;
    if let Some(id) = &id {
        *slot = Some((account, id.clone()));
    }
    Ok(id)
}

async fn ensure_folder(
    g: &Guangya,
    found: Option<String>,
    create: bool,
) -> Result<Option<String>, Fail> {
    if found.is_some() || !create {
        return Ok(found);
    }
    let answer = g
        .call(
            "/userres/v1/file/create_dir",
            json!({ "parentId": "", "dirName": DOWNLOADS_FOLDER }),
            15000,
        )
        .await?;
    let id = id_text(&answer["data"]["fileId"]);
    if id.is_empty() {
        return Err(Fail::new(
            502,
            "Guangyapan did not create the downloads folder.",
        ));
    }
    Ok(Some(id))
}

fn seconds(v: &Value) -> f64 {
    let n = v
        .as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .unwrap_or(0.0);
    if n > 1e12 {
        n / 1000.0
    } else {
        n
    }
}

pub fn file_row(row: &Value, parent: &str) -> Option<Value> {
    let id = id_text(&row["fileId"]);
    let name = row["fileName"].as_str().filter(|n| !n.trim().is_empty())?;
    if id.is_empty() {
        return None;
    }
    let is_folder = row["resType"].as_i64() == Some(2);
    let time = [&row["utime"], &row["ctime"]]
        .iter()
        .map(|v| seconds(v))
        .find(|t| *t > 1e9)
        .unwrap_or(0.0);
    Some(json!({
        "id": id,
        "parentCid": parent,
        "name": name,
        "isFolder": is_folder,
        "size": if is_folder { 0 } else { as_bytes(&row["fileSize"]).unwrap_or(0) },
        "playLong": 0,
        "pickcode": Value::Null,
        "time": time.floor(),
        "legacy": false,
    }))
}

async fn yun_list(g: &Guangya, q: &HashMap<String, String>) -> Result<(u16, Value), Fail> {
    if g.token().is_none() {
        return Ok(error(401, "Sign in to Guangyapan to see your files."));
    }

    if q.get("saved").is_some_and(|v| !v.is_empty() && v != "0") {
        return Ok(error(404, "No saved Cloud listing."));
    }
    let force_refresh = q.get("refresh").map(String::as_str) == Some("1");
    if force_refresh {
        *g.folder.lock().await = None;
    }
    let was_cached = !force_refresh && g.folder.lock().await.is_some();
    let create = !q.get("readOnly").is_some_and(|v| v == "1");
    let empty = || {
        Ok((
            200,
            json!({ "ok": true, "cid": "", "legacyCid": Value::Null, "primaryCount": 0, "legacyCount": 0, "items": [] }),
        ))
    };
    let Some(mut folder) = resolve_folder(g, create).await? else {
        return empty();
    };
    let rows = match list_folder(g, &folder, 50).await {
        Ok(rows) => rows,
        Err(err) if was_cached && !err.temporary && !matches!(err.status, 401 | 429) => {
            *g.folder.lock().await = None;
            let Some(fresh) = resolve_folder(g, create).await? else {
                return empty();
            };
            if fresh == folder {
                return Err(err);
            }
            folder = fresh;
            list_folder(g, &folder, 50).await?
        }
        Err(err) => return Err(err),
    };
    let items: Vec<Value> = rows
        .iter()
        .filter_map(|row| file_row(row, &folder))
        .collect();
    Ok((
        200,
        json!({ "ok": true, "cid": folder, "legacyCid": Value::Null, "primaryCount": items.len(), "legacyCount": 0, "items": items }),
    ))
}

async fn folder_size(g: &Guangya, q: &HashMap<String, String>) -> Result<(u16, Value), Fail> {
    let id = safe_id(q.get("cid").map(|s| Value::String(s.clone())).as_ref())?;
    let answer = g
        .call(
            "/userres/v1/file/get_file_detail",
            json!({ "fileId": id }),
            20000,
        )
        .await?;
    let size = as_bytes(&answer["data"]["sizeInfo"]["size"])
        .ok_or_else(|| Fail::new(502, "Size unavailable"))?;
    Ok((200, json!({ "ok": true, "size": size })))
}

async fn delete(g: &Guangya, body: &Value) -> Result<(u16, Value), Fail> {
    let id = safe_id(body.get("id"))?;
    let answer = g
        .call(
            "/userres/v1/file/delete_file",
            json!({ "fileIds": [id] }),
            20000,
        )
        .await?;

    let job = id_text(&answer["data"]["taskId"]);
    if !job.is_empty() {
        for _ in 0..10 {
            tokio::time::sleep(std::time::Duration::from_millis(700)).await;
            match g
                .call(
                    "/userres/v1/get_task_status",
                    json!({ "taskId": job }),
                    10000,
                )
                .await
            {
                Ok(state) => match state["data"]["status"].as_i64() {
                    Some(2) => break,
                    Some(3) => {
                        let detail = state["data"]["detail"]["msg"].as_str().unwrap_or("unknown");
                        return Ok(error(
                            502,
                            &format!("Guangyapan did not move it to the Recycle Bin ({detail})."),
                        ));
                    }
                    _ => {}
                },
                Err(_) => break,
            }
        }
    }
    Ok((
        200,
        json!({ "success": true, "message": "Moved to Guangyapan Recycle Bin", "recycledHashes": Value::Null }),
    ))
}

static BTIH: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)btih:([a-z0-9]{32,40})").unwrap());

pub fn task_hash(g: Option<&Guangya>, task: &Value) -> String {
    for key in ["res", "url", "resUrl", "originUrl", "sourceUrl", "link"] {
        if let Some(text) = task[key].as_str() {
            if let Some(m) = BTIH.captures(text) {
                if let Some(hash) = crate::engine::cloud::api::normalize_offline_hash(Some(&json!(
                    m[1].to_string()
                ))) {
                    return hash;
                }
            }
            if let Some(hash) = crate::engine::cloud::api::ed2k_identity(text) {
                return hash;
            }
        }
    }
    for key in ["infoHash", "info_hash", "hash"] {
        if let Some(hash) = crate::engine::cloud::api::normalize_offline_hash(task.get(key)) {
            return hash;
        }
    }
    let id = id_text(&task["taskId"]);
    if let Some(g) = g {
        if let Some((hash, _)) = g.task_ids.lock().iter().find(|(_, t)| **t == id) {
            return hash.clone();
        }
    }
    if id.is_empty() {
        String::new()
    } else {
        format!("gytask-{id}")
    }
}

fn percent(task: &Value) -> f64 {
    let raw = task["progress"]
        .as_f64()
        .or_else(|| {
            task["progress"]
                .as_str()
                .and_then(|s| s.trim().trim_end_matches('%').parse().ok())
        })
        .unwrap_or(0.0);
    if raw.is_finite() {
        raw.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

async fn list_tasks(g: &Guangya, states: &[i64], page_ms: u64) -> Result<Vec<Value>, Fail> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..5 {
        let mut body = json!({ "pageSize": 100, "status": states });
        if let Some(c) = &cursor {
            body["cursor"] = json!(c);
        }
        let answer = g
            .call("/cloudcollection/v1/list_task", body, page_ms)
            .await?;
        out.extend(
            answer["data"]["list"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
        let next = answer["data"]["cursor"]
            .as_str()
            .filter(|c| !c.is_empty())
            .map(str::to_string);
        if answer["data"]["hasMore"].as_bool() != Some(true) || next.is_none() || next == cursor {
            break;
        }
        cursor = next;
    }
    Ok(out)
}

async fn all_tasks(g: &Guangya) -> Result<Vec<Value>, Fail> {
    tasks_with_budget(g, 20000).await
}

async fn tasks_with_budget(g: &Guangya, page_ms: u64) -> Result<Vec<Value>, Fail> {
    let mut tasks = list_tasks(g, &ACTIVE_STATES, page_ms).await?;
    tasks.extend(list_tasks(g, &DONE_STATES, page_ms).await?);

    tasks.retain(|t| t["status"].as_i64() != Some(4));
    let ids: Vec<(String, String)> = tasks
        .iter()
        .map(|t| (task_hash(Some(g), t), id_text(&t["taskId"])))
        .filter(|(h, id)| !h.is_empty() && !id.is_empty())
        .collect();
    let mut known = g.task_ids.lock();
    for (hash, id) in ids {
        known.insert(hash, id);
    }
    Ok(tasks)
}

fn find_task<'a>(g: &Guangya, tasks: &'a [Value], hash: &str) -> Option<&'a Value> {
    let known = g.task_ids.lock().get(hash).cloned();
    tasks
        .iter()
        .find(|t| t["status"].as_i64() != Some(4) && task_hash(Some(g), t) == hash)
        .or_else(|| {
            known.and_then(|id| {
                tasks
                    .iter()
                    .find(|t| t["status"].as_i64() != Some(4) && id_text(&t["taskId"]) == id)
            })
        })
}

fn completed_task_present(task: &Value, folder_rows: &[Value]) -> bool {
    let file_id = id_text(&task["fileId"]);
    if !file_id.is_empty() {
        return folder_rows
            .iter()
            .any(|row| id_text(&row["fileId"]) == file_id);
    }
    let name = task["fileName"]
        .as_str()
        .or_else(|| task["name"].as_str())
        .unwrap_or("")
        .trim();
    if name.is_empty() {
        return false;
    }
    folder_rows
        .iter()
        .any(|row| row["fileName"].as_str().map(str::trim) == Some(name))
}

async fn offline_add(g: &Guangya, body: &Value) -> Result<(u16, Value), Fail> {
    let normalized =
        match crate::engine::cloud::api::normalize_magnet(body.get("magnet"), body.get("title")) {
            Ok(Ok(n)) => n,
            Ok(Err(message)) => {
                return Ok(error(
                    400,
                    &message.replace("115 offline-download", "cloud-add"),
                ))
            }
            Err(e) => return Ok(error(400, &e.message)),
        };
    if g.token().is_none() {
        return Ok(error(401, "Sign in to Guangyapan before saving."));
    }
    let operation = body
        .get("operationId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(receipt) = operation
        .as_ref()
        .and_then(|op| g.operations.lock().get(op).cloned())
    {
        return Ok((200, receipt));
    }
    let hash = normalized.hash.clone();

    let release = body
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let identity = {
        let (engine, body, release) = (g.engine.upgrade(), body.clone(), release.clone());
        tokio::spawn(async move {
            match engine {
                Some(engine) => {
                    crate::engine::cloud_posters::save_identity(&engine, &body, &release).await
                }
                None => None,
            }
        })
    };
    let was_cached = g.folder.lock().await.is_some();
    let mut folder = downloads_folder(g).await?;

    let mut existing = all_tasks(g)
        .await
        .ok()
        .and_then(|tasks| find_task(g, &tasks, &hash).cloned());
    if let Some(task) = existing.as_ref() {
        if DONE_STATES.contains(&task["status"].as_i64().unwrap_or(-1)) {
            let folder_rows = match list_folder(g, &folder, 50).await {
                Ok(rows) => Some(rows),
                Err(err) if was_cached && !err.temporary && !matches!(err.status, 401 | 429) => {
                    *g.folder.lock().await = None;
                    if let Ok(fresh) = downloads_folder(g).await {
                        if fresh != folder {
                            folder = fresh;
                            list_folder(g, &folder, 50).await.ok()
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                Err(_) => None,
            };
            if let Some(rows) = folder_rows {
                if !completed_task_present(task, &rows) {
                    let stale_id = id_text(&task["taskId"]);
                    if !stale_id.is_empty() {
                        stop_task(g, &stale_id).await?;
                    }
                    g.task_ids.lock().remove(&hash);
                    g.progress.lock().remove(&hash);
                    existing = None;
                }
            }
        }
    }
    let receipt = if let Some(task) = existing {
        let failed = task["status"].as_i64() == Some(3);
        if failed {
            json!({ "success": false, "hash": hash, "error": "Guangyapan already has a failed download of this release. Remove it in Cloud before saving again." })
        } else {
            json!({ "success": true, "duplicate": true, "hash": hash, "identity": Value::Null, "taskId": id_text(&task["taskId"]), "message": "Already in Guangyapan downloads" })
        }
    } else {
        let mut answer = g
            .call(
                "/cloudcollection/v1/create_task",
                json!({ "url": normalized.magnet, "parentId": folder }),
                30000,
            )
            .await;
        if let Err(ref e) = answer {
            if was_cached && !matches!(e.status, 401 | 429 | 504) {
                *g.folder.lock().await = None;
                if let Ok(fresh) = downloads_folder(g).await {
                    if fresh != folder {
                        folder = fresh;
                        answer = g
                            .call(
                                "/cloudcollection/v1/create_task",
                                json!({ "url": normalized.magnet, "parentId": folder }),
                                30000,
                            )
                            .await;
                    }
                }
            }
        }
        let answer = match answer {
            Ok(a) => a,
            Err(e) if e.status == 401 || e.status == 429 => return Err(e),

            Err(e) => {
                return Ok((
                    200,
                    json!({ "success": false, "uncertain": e.status == 504, "hash": hash, "error": e.message }),
                ))
            }
        };
        let task_id = id_text(&answer["data"]["taskId"]);
        if task_id.is_empty() {
            return Ok((
                200,
                json!({ "success": false, "uncertain": true, "hash": hash, "error": "Guangyapan did not confirm the save. Check Cloud before trying again." }),
            ));
        }
        g.task_ids.lock().insert(hash.clone(), task_id.clone());
        json!({ "success": true, "duplicate": false, "hash": hash, "identity": Value::Null, "taskId": task_id, "message": "Saved to Guangyapan downloads" })
    };
    let mut receipt = receipt;
    if receipt["success"] == json!(true) {
        let identity = identity.await.ok().flatten();
        if let (Some(engine), Some(account)) = (g.engine.upgrade(), g.session()) {
            let cache = crate::engine::cloud_posters::cache(&engine);
            if cache
                .remember(
                    &account,
                    &format!("gy-{hash}"),
                    &hash,
                    &folder,
                    &release,
                    vec![],
                    identity.as_ref(),
                )
                .await
                .is_err()
            {
                crate::log::log(
                    "[Cloud posters] The saved search identity could not be retained locally.",
                );
            }
        }
        receipt["identity"] = identity.unwrap_or(Value::Null);
    }
    if let Some(op) = operation {
        g.operations.lock().insert(op, receipt.clone());
    }
    Ok((200, receipt))
}

async fn offline_downloads(g: &Guangya) -> Result<(u16, Value), Fail> {
    if g.token().is_none() {
        return Ok(error(401, "Sign in to Guangyapan to see downloads."));
    }

    let page_ms = if cfg!(feature = "web") { 45000 } else { 20000 };
    let list = tasks_with_budget(g, page_ms).await?;
    let now = now_ms();
    let mut previous = g.progress.lock().clone();
    let mut seen = HashMap::new();
    let mut hashes = HashSet::new();
    let mut tasks = Vec::new();
    for t in &list {
        let state_code = t["status"].as_i64().unwrap_or(-1);
        let hash = task_hash(Some(g), t);
        if state_code == 4 || hash.is_empty() || !hashes.insert(hash.clone()) {
            continue;
        }
        let pct = if DONE_STATES.contains(&state_code) {
            100.0
        } else {
            percent(t)
        };
        let added_at = ["createTime", "ctime", "createdAt", "addTime"]
            .iter()
            .map(|k| seconds(&t[*k]))
            .find(|s| *s > 1e9)
            .map(|s| (s * 1000.0) as i64);
        let changed_at = match previous.remove(&hash) {
            Some((before, at)) if before == pct => at,
            Some(_) => now,
            None => added_at.unwrap_or(now).min(now),
        };
        seen.insert(hash.clone(), (pct, changed_at));
        let idle = now - changed_at;
        let state = match state_code {
            3 => "failed",
            2 | 5 => "done",
            _ if idle >= STALL_AFTER_MS => "stalled",
            _ => "downloading",
        };
        let name = t["fileName"]
            .as_str()
            .or_else(|| t["name"].as_str())
            .unwrap_or("Download");
        tasks.push(json!({
            "hash": hash,
            "name": name,
            "percent": pct,
            "size": as_bytes(&t["totalSize"]).unwrap_or(0),
            "rate": as_bytes(&t["speed"]).unwrap_or(0),
            "state": state,
            "idleMs": idle.max(0),
            "addedAt": added_at,
            "fileId": Some(id_text(&t["fileId"])).filter(|id| !id.is_empty()),
            "error": if state_code == 3 { t["errMsg"].as_str().map(str::to_string) } else { None },
        }));
    }
    *g.progress.lock() = seen;
    Ok((200, json!({ "ok": true, "tasks": tasks })))
}

async fn stop_task(g: &Guangya, task_id: &str) -> Result<(), Fail> {
    g.call(
        "/cloudcollection/v2/delete_task",
        json!({ "taskIds": [task_id], "deleteFile": false }),
        20000,
    )
    .await
    .map(|_| ())
}

fn hash_of(body: &Value) -> Option<String> {
    let raw = body
        .get("hash")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if raw.starts_with("gytask-") && SAFE_ID.is_match(&raw[7..]) {
        return Some(raw);
    }
    crate::engine::cloud::api::normalize_offline_hash(body.get("hash"))
}

fn task_id_of(hash: &str, task: Option<&Value>) -> Option<String> {
    task.map(|t| id_text(&t["taskId"]))
        .filter(|id| !id.is_empty())
        .or_else(|| hash.strip_prefix("gytask-").map(str::to_string))
}

async fn offline_remove(g: &Guangya, body: &Value) -> Result<(u16, Value), Fail> {
    let Some(hash) = hash_of(body) else {
        return Ok(error(400, "A valid BTIH hash is required."));
    };
    if g.token().is_none() {
        return Ok(error(
            401,
            "Sign in to Guangyapan before removing a download.",
        ));
    }
    let tasks = all_tasks(g).await?;
    let Some(task) = find_task(g, &tasks, &hash).cloned() else {
        g.task_ids.lock().remove(&hash);
        return Ok((
            200,
            json!({ "success": true, "hash": hash, "removed": true, "alreadyGone": true }),
        ));
    };
    if DONE_STATES.contains(&task["status"].as_i64().unwrap_or(-1)) {
        return Ok(error(
            409,
            "This download already finished. Its files are in Cloud.",
        ));
    }
    let id = task_id_of(&hash, Some(&task))
        .ok_or_else(|| Fail::new(502, "Guangyapan did not identify this download."))?;
    stop_task(g, &id).await?;
    g.task_ids.lock().remove(&hash);
    g.progress.lock().remove(&hash);
    Ok((
        200,
        json!({ "success": true, "hash": hash, "removed": true }),
    ))
}

async fn offline_cancel(g: &Guangya, body: &Value) -> Result<(u16, Value), Fail> {
    let Some(hash) = hash_of(body) else {
        return Ok(error(400, "A valid BTIH hash is required."));
    };
    if g.token().is_none() {
        return Ok(error(401, "Sign in to Guangyapan before cancelling."));
    }
    let receipt = body
        .get("operationId")
        .and_then(Value::as_str)
        .and_then(|op| g.operations.lock().get(op).cloned());
    if receipt.as_ref().is_some_and(|r| {
        r["duplicate"] == json!(true)
            || (r["success"] == json!(false) && r["uncertain"] != json!(true))
    }) {
        return Ok((
            200,
            json!({ "success": true, "hash": hash, "taskCancelled": true, "cleanupPreserved": false }),
        ));
    }
    let tasks = all_tasks(g).await?;
    let task = find_task(g, &tasks, &hash).cloned();
    let id = receipt
        .as_ref()
        .map(|r| id_text(&r["taskId"]))
        .filter(|id| !id.is_empty())
        .or_else(|| task_id_of(&hash, task.as_ref()));
    let Some(id) = id.filter(|id| tasks.iter().any(|t| id_text(&t["taskId"]) == *id)) else {
        return Ok((
            200,
            json!({ "success": true, "hash": hash, "taskCancelled": true, "cleanupPreserved": false }),
        ));
    };
    stop_task(g, &id).await?;
    g.task_ids.lock().remove(&hash);
    Ok((
        200,
        json!({ "success": true, "hash": hash, "deletedFile": false, "taskCancelled": true, "cleanupPreserved": true, "warning": PRESERVED }),
    ))
}
