use super::{guangya, now_ms, Bound, Fail, Guangya, DOWNLOADS_FOLDER};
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
    let g = g.bind();
    let session = g.session();
    if matches!(
        route,
        Route::OfflineAdd | Route::Delete | Route::OfflineRemove | Route::OfflineCancel
    ) && (session.is_none() || body["cloudSession"].as_str() != session.as_deref())
    {
        return error(409, "Refresh Cloud before changing this account.");
    }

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
            if let Err(e) = g.sign_out() {
                return fail(e);
            }
            (200, json!({ "ok": true }))
        }
    };

    if !matches!(route, Route::QrStatus | Route::SignOut) {
        if let Err(e) = g.check() {
            return if status == 401 {
                (status, out)
            } else {
                fail(e)
            };
        }
        if let (Some(session), Some(obj)) = (session, out.as_object_mut()) {
            obj.insert("session".into(), json!(session));
            obj.insert("account".into(), json!(g.current_account()));
        }
    }
    (status, out)
}

async fn assets(g: &Bound<'_>, max_age_ms: i64) -> Result<Value, Fail> {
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

async fn auth_status(g: &Bound<'_>) -> (u16, Value) {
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

async fn storage(g: &Bound<'_>) -> Result<(u16, Value), Fail> {
    let data = assets(g, 30000).await?;
    Ok((200, json!({ "ok": true, "storage": parse_storage(&data)? })))
}

async fn qr_token(g: &Bound<'_>) -> Result<(u16, Value), Fail> {
    let uid = super::random_hex(12);
    *g.qr.lock() = Some((uid.clone(), None));
    let (url, attempt) = g.device_code().await?;
    let time = attempt.expires_at;
    {
        let _slot = g.checked()?;
        let mut qr = g.qr.lock();
        let (_, pending) = qr
            .as_mut()
            .filter(|(key, _)| key == &uid)
            .ok_or_else(|| Fail::new(409, "A newer sign-in code was requested."))?;
        *pending = Some(attempt);
    }
    Ok((
        200,
        json!({ "ok": true, "qrcodeUrl": url, "uid": uid, "time": time, "sign": "" }),
    ))
}

async fn qr_status(g: &Bound<'_>, q: &HashMap<String, String>) -> Result<(u16, Value), Fail> {
    let uid = q.get("uid").cloned().unwrap_or_default();
    let attempt = {
        let mut qr = g.qr.lock();
        let now = now_ms();
        match qr
            .as_mut()
            .filter(|(key, _)| key == &uid)
            .and_then(|(_, a)| a.as_mut())
        {
            None => return Ok((200, json!({ "ok": true, "status": -1 }))),
            Some(a) if a.expires_at <= now => {
                *qr = None;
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
            let session = g.accept_qr(&uid, token)?;
            Ok((
                200,
                json!({ "ok": true, "status": 2, "authenticated": true, "session": session }),
            ))
        }
        Err(e) if e.status == 410 => {
            let mut qr = g.qr.lock();
            if qr.as_ref().is_some_and(|(key, _)| key == &uid) {
                *qr = None;
            }
            Ok((200, json!({ "ok": true, "status": -1 })))
        }
        Err(e) if e.status == 403 => {
            let mut qr = g.qr.lock();
            if qr.as_ref().is_some_and(|(key, _)| key == &uid) {
                *qr = None;
            }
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

#[derive(Default)]
struct Listing {
    rows: Vec<Value>,
    ids: HashSet<String>,
    total: Option<usize>,
    complete: bool,
}

fn incomplete() -> Fail {
    Fail::temporary(
        502,
        "Guangyapan returned an incomplete listing. Refresh Cloud and try again.",
    )
}

fn total_count(data: &Value) -> Result<Option<usize>, Fail> {
    match data.get("total") {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .or_else(|| value.as_str()?.parse().ok())
            .and_then(|n| usize::try_from(n).ok())
            .map(Some)
            .ok_or_else(incomplete),
    }
}

impl Listing {
    fn require_complete(&self) -> Result<&[Value], Fail> {
        if self.complete {
            Ok(&self.rows)
        } else {
            Err(incomplete())
        }
    }

    // Only advertise a complete snapshot when the server and the rows agree.
    fn page(&mut self, data: &Value, parent: &str) -> Result<bool, Fail> {
        let total = total_count(data)?;
        if !self.rows.is_empty() && self.total != total {
            return Err(incomplete());
        }
        self.total = total;
        let more = data
            .get("hasMore")
            .map(|v| v.as_bool().ok_or_else(incomplete))
            .transpose()?;
        let rows = match data.get("list") {
            Some(Value::Array(list)) if list.len() <= 100 => list.as_slice(),
            None | Some(Value::Null) if total == Some(0) => &[],
            _ => return Err(incomplete()),
        };
        for row in rows {
            let id = safe_id(row.get("fileId")).map_err(|_| incomplete())?;
            if id == "0"
                || !self.ids.insert(id)
                || row["fileName"].as_str().is_none_or(|s| s.trim().is_empty())
                || row["resType"].as_i64().is_none()
                || row.get("parentId").is_some_and(|p| {
                    id_text(p) != parent && !(parent.is_empty() && id_text(p) == "0")
                })
            {
                return Err(incomplete());
            }
            self.rows.push(row.clone());
        }
        if total.is_some_and(|n| self.rows.len() > n) {
            return Err(incomplete());
        }
        self.complete = match total {
            Some(n) => n == self.rows.len() && more != Some(true),
            None => more == Some(false),
        };
        Ok(!self.complete
            && rows.len() == 100
            && more != Some(false)
            && total != Some(self.rows.len()))
    }
}

async fn list_folder(g: &Bound<'_>, parent: &str, max_pages: usize) -> Result<Listing, Fail> {
    let mut listing = Listing::default();
    for page in 0..max_pages {
        let answer = g.call("/userres/v1/file/get_file_list", json!({ "parentId": parent, "page": page, "pageSize": 100, "orderBy": 3, "sortType": 1 }), 20000).await?;
        if !listing.page(&answer["data"], parent)? {
            break;
        }
    }
    Ok(listing)
}

async fn downloads_folder(g: &Bound<'_>) -> Result<String, Fail> {
    resolve_folder(g, true)
        .await?
        .ok_or_else(|| Fail::new(502, "Guangyapan did not create the downloads folder."))
}

async fn resolve_folder(g: &Bound<'_>, create: bool) -> Result<Option<String>, Fail> {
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
        .require_complete()?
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
    g: &Bound<'_>,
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
    if !SAFE_ID.is_match(&id) || id == "0" {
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

async fn yun_list(g: &Bound<'_>, q: &HashMap<String, String>) -> Result<(u16, Value), Fail> {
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
            json!({ "ok": true, "complete":true, "cid": "", "legacyCid": Value::Null, "primaryCount": 0, "legacyCount": 0, "items": [] }),
        ))
    };
    let Some(mut folder) = resolve_folder(g, create).await? else {
        return empty();
    };
    let posters =
        if let (Some(engine), Some(owner)) = (g.service.engine.upgrade(), g.current_account()) {
            let cache = crate::engine::cloud_posters::cache(&engine);
            cache
                .begin(&owner)
                .await
                .ok()
                .map(|ticket| (cache, owner, ticket))
        } else {
            None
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
    let mut items: Vec<Value> = rows
        .rows
        .iter()
        .filter_map(|row| file_row(row, &folder))
        .collect();
    let complete = rows.complete && items.len() == rows.rows.len();
    if let Some((cache, owner, ticket)) = posters.filter(|_| complete) {
        g.check()?;
        {
            let done = g.completed_files.lock();
            for item in &mut items {
                if let Some(hash) = item["id"].as_str().and_then(|id| done.get(id)) {
                    item["hash"] = json!(hash);
                }
            }
        }
        if cache
            .reconcile(
                &owner,
                ticket,
                items.clone(),
                vec![("downloads".into(), Some(folder.clone()))],
            )
            .await
            == Ok(true)
        {
            let pending: HashSet<_> = cache
                .pending(&owner)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.hash)
                .collect();
            for item in &items {
                let Some(hash) = item["hash"].as_str().filter(|h| pending.contains(*h)) else {
                    continue;
                };
                g.check()?;
                let _ = cache
                    .bind(
                        &owner,
                        ticket,
                        &format!("gy-{hash}"),
                        item["id"].as_str().unwrap_or_default(),
                        item["name"].as_str().unwrap_or_default(),
                        &folder,
                    )
                    .await;
            }
        }
        g.check()?;
    }
    Ok((
        200,
        json!({ "ok": true, "complete": complete, "cid": folder, "legacyCid": Value::Null, "primaryCount": items.len(), "legacyCount": 0, "items": items }),
    ))
}

async fn folder_size(g: &Bound<'_>, q: &HashMap<String, String>) -> Result<(u16, Value), Fail> {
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

fn delete_target(body: &Value) -> Result<(String, String), Fail> {
    let id = safe_id(body.get("id"))?;
    let parent = safe_id(body.get("parentCid"))?;
    if body["confirmed"] != true || id == parent || id == "0" || parent == "0" {
        return Err(Fail::new(400, "Confirm a file in your downloads folder."));
    }
    Ok((id, parent))
}

fn deletion_result(state: &Value) -> Result<Option<Value>, Fail> {
    match state["data"]["status"].as_i64() {
        Some(2) => Ok(Some(
            json!({ "success": true, "message": "Moved to Guangyapan Recycle Bin", "recycledHashes": Value::Null }),
        )),
        Some(3) => Err(Fail::new(
            502,
            "Guangyapan could not move this item to the Recycle Bin.",
        )),
        _ => Ok(None),
    }
}

async fn delete(g: &Bound<'_>, body: &Value) -> Result<(u16, Value), Fail> {
    let (id, parent) = delete_target(body)?;
    let _write = g.writes.lock().await;
    g.check()?;
    *g.folder.lock().await = None;
    if resolve_folder(g, false).await?.as_ref() != Some(&parent) {
        return Err(Fail::new(
            409,
            "The downloads folder changed. Refresh Cloud.",
        ));
    }
    let listing = list_folder(g, &parent, 50).await?;
    listing.require_complete()?;
    if !listing.ids.contains(&id) {
        return Err(Fail::new(
            409,
            "This file is no longer in the downloads folder. Refresh Cloud.",
        ));
    }
    let answer = g
        .call(
            "/userres/v1/file/delete_file",
            json!({ "fileIds": [id] }),
            20000,
        )
        .await?;
    let job = id_text(&answer["data"]["taskId"]);
    if SAFE_ID.is_match(&job) && job != "0" {
        for _ in 0..10 {
            tokio::time::sleep(std::time::Duration::from_millis(700)).await;
            let state = match g
                .call(
                    "/userres/v1/get_task_status",
                    json!({ "taskId": job }),
                    10000,
                )
                .await
            {
                Ok(state) => state,
                Err(e) if matches!(e.status, 401 | 409) => return Err(e),
                Err(_) => break,
            };
            if state["data"]
                .get("taskId")
                .is_some_and(|v| id_text(v) != job)
            {
                break;
            }
            if let Some(receipt) = deletion_result(&state)? {
                return Ok((200, receipt));
            }
        }
    }
    Ok((
        202,
        json!({"success":false,"pending":true,"message":"Deletion is unconfirmed. Refresh Cloud to check before trying again."}),
    ))
}

fn task_hash(g: Option<&Bound<'_>>, task: &Value) -> String {
    for key in ["res", "url", "resUrl", "originUrl", "sourceUrl", "link"] {
        if let Some(text) = task[key].as_str() {
            if let Some(hash) = crate::engine::search::crawl_utils::magnet_btih(text) {
                return hash;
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

async fn list_tasks(g: &Bound<'_>, states: &[i64], page_ms: u64) -> Result<Vec<Value>, Fail> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    let mut seen = HashSet::new();
    let mut ids = HashSet::new();
    let mut total = None;
    for page in 0..5 {
        let mut body = json!({ "pageSize": 100, "status": states });
        if let Some(c) = &cursor {
            body["cursor"] = json!(c);
        }
        let answer = g
            .call("/cloudcollection/v1/list_task", body, page_ms)
            .await?;
        let data = &answer["data"];
        let next_total = total_count(data)?;
        if page > 0 && total != next_total {
            return Err(incomplete());
        }
        total = next_total;
        let list = data["list"].as_array().ok_or_else(incomplete)?;
        for t in list {
            let id = id_text(&t["taskId"]);
            if id.is_empty()
                || !ids.insert(id)
                || !t["status"].as_i64().is_some_and(|s| states.contains(&s))
            {
                return Err(incomplete());
            }
        }
        out.extend(list.iter().cloned());
        let more = data
            .get("hasMore")
            .map(|v| v.as_bool().ok_or_else(incomplete))
            .transpose()?;
        if more == Some(false) || (more.is_none() && total == Some(out.len())) {
            return if total.is_none_or(|n| n == out.len()) {
                Ok(out)
            } else {
                Err(incomplete())
            };
        }
        if more != Some(true) || list.is_empty() || total.is_some_and(|n| out.len() >= n) {
            return Err(incomplete());
        }
        let next = data["cursor"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(incomplete)?;
        if !seen.insert(next.to_string()) {
            return Err(incomplete());
        }
        cursor = Some(next.to_string());
    }
    Err(incomplete())
}

async fn all_tasks(g: &Bound<'_>) -> Result<Vec<Value>, Fail> {
    tasks_with_budget(g, 20000).await
}

async fn tasks_with_budget(g: &Bound<'_>, page_ms: u64) -> Result<Vec<Value>, Fail> {
    let observed = chrono::Utc::now().timestamp();
    let mut tasks = list_tasks(g, &ACTIVE_STATES, page_ms).await?;
    tasks.extend(list_tasks(g, &DONE_STATES, page_ms).await?);

    tasks.retain(|t| t["status"].as_i64() != Some(4));
    let ids: Vec<(String, String)> = tasks
        .iter()
        .map(|t| (task_hash(Some(g), t), id_text(&t["taskId"])))
        .filter(|(h, id)| !h.is_empty() && !id.is_empty())
        .collect();
    if let (Some(engine), Some(owner)) = (g.service.engine.upgrade(), g.current_account()) {
        g.check()?;
        // A task can move between pages during enumeration. Only bind an
        // unambiguous completed file ID. Active observations always win.
        let mut states = HashMap::new();
        let mut finished = HashMap::new();
        let mut by_hash = HashMap::new();
        for task in &tasks {
            let hash = task_hash(Some(g), task);
            if hash.is_empty() {
                continue;
            }
            let state = task["status"].as_i64();
            *states.entry(hash.clone()).or_insert(true) &= matches!(state, Some(2 | 3 | 5));
            if matches!(state, Some(2 | 5)) {
                if let Ok(id) = safe_id(task.get("fileId")) {
                    by_hash
                        .entry(hash.clone())
                        .and_modify(|v: &mut String| {
                            if *v != id {
                                v.clear()
                            }
                        })
                        .or_insert(id.clone());
                    finished
                        .entry(id)
                        .and_modify(|v: &mut String| {
                            if *v != hash {
                                v.clear()
                            }
                        })
                        .or_insert(hash);
                }
            }
        }
        finished.retain(|id, h| states.get(h) == Some(&true) && by_hash.get(h) == Some(id));
        *g.completed_files.lock() = finished;
        let _ = crate::engine::cloud_posters::cache(&engine)
            .reconcile_saves(&owner, states, observed)
            .await;
        g.check()?;
    }
    let mut known = g.task_ids.lock();
    let present: HashSet<_> = tasks.iter().map(|t| id_text(&t["taskId"])).collect();
    known.retain(|_, id| present.contains(id));
    for (hash, id) in ids {
        known.insert(hash, id);
    }
    Ok(tasks)
}

fn find_task<'a>(g: &Bound<'_>, tasks: &'a [Value], hash: &str) -> Option<&'a Value> {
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

async fn offline_add(g: &Bound<'_>, body: &Value) -> Result<(u16, Value), Fail> {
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
    let operation = body["operationId"]
        .as_str()
        .filter(|s| SAFE_ID.is_match(s))
        .ok_or_else(|| Fail::new(400, "A save operation ID is required."))?;
    let _write = g.writes.lock().await;
    g.check()?;
    let hash = normalized.hash.clone();
    let unresolved = {
        let mut ops = g.operations.lock();
        if let Some(receipt) = ops.get(operation) {
            if receipt["hash"] != hash {
                return Err(Fail::new(
                    409,
                    "That save ID belongs to a different download.",
                ));
            }
            if receipt["uncertain"] != true {
                return Ok((200, receipt.clone()));
            }
        }
        if ops.len() >= 1024 {
            ops.retain(|_, r| r["uncertain"] == true);
            if ops.len() >= 1024 {
                return Err(Fail::new(409, "Check pending Cloud downloads first."));
            }
        }
        ops.values()
            .any(|r| r["hash"] == hash && r["uncertain"] == true)
    };
    let tasks = all_tasks(g).await?;
    let existing = find_task(g, &tasks, &hash);
    let uncertain = json!({"operationId":operation,"success":false,"uncertain":true,"hash":hash,
        "error":"Guangyapan did not confirm the save. Check Cloud before trying again."});
    if unresolved && existing.is_none() {
        return Ok((200, uncertain));
    }
    let folder = if existing.is_some() {
        resolve_folder(g, false).await?.ok_or_else(incomplete)?
    } else {
        downloads_folder(g).await?
    };
    let release = body
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if let Some(task) = existing {
        if DONE_STATES.contains(&task["status"].as_i64().unwrap_or(-1)) {
            let listing = list_folder(g, &folder, 50).await?;
            if !completed_task_present(task, listing.require_complete()?) {
                return Err(Fail::new(409,"The completed task's file could not be confirmed. Check Cloud before saving again."));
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
        // Record ambiguity before dispatch, including cancellation between send and receipt.
        g.operations
            .lock()
            .insert(operation.to_owned(), uncertain.clone());
        let answer = match g
            .call(
                "/cloudcollection/v1/create_task",
                json!({ "url": normalized.magnet, "parentId": folder }),
                30000,
            )
            .await
        {
            Ok(answer) => answer,
            Err(e) if matches!(e.status, 401 | 429 | 409) => {
                g.operations.lock().remove(operation);
                return Err(e);
            }
            Err(_) => return Ok((200, uncertain)),
        };
        let task_id = id_text(&answer["data"]["taskId"]);
        if task_id.is_empty() || task_id == "0" {
            return Ok((200, uncertain));
        }
        g.task_ids.lock().insert(hash.clone(), task_id.clone());
        json!({ "success": true, "duplicate": false, "hash": hash, "identity": Value::Null, "taskId": task_id, "message": "Saved to Guangyapan downloads" })
    };
    let mut receipt = receipt;
    receipt["operationId"] = json!(operation);
    g.check()?;
    if receipt["success"] == true {
        {
            let mut ops = g.operations.lock();
            ops.retain(|_, r| r["hash"] != hash || r["uncertain"] != true);
            ops.insert(operation.to_owned(), receipt.clone());
        }
        if let (Some(engine), Some(account)) = (g.service.engine.upgrade(), g.current_account()) {
            let identity =
                crate::engine::cloud_posters::save_identity(&engine, body, &release).await;
            g.check()?;
            let cache = crate::engine::cloud_posters::cache(&engine);
            if cache
                .remember(
                    &account,
                    crate::engine::cloud_posters::SavedRelease {
                        id: &format!("gy-{hash}"),
                        hash: &hash,
                        parent: &folder,
                        name: &release,
                        before_ids: vec![],
                        identity: identity.as_ref(),
                    },
                )
                .await
                .is_err()
            {
                crate::log::log(
                    "[Cloud posters] The saved search identity could not be retained locally.",
                );
            }
            receipt["identity"] = identity.unwrap_or(Value::Null);
            g.operations
                .lock()
                .insert(operation.to_owned(), receipt.clone());
        }
    }
    Ok((200, receipt))
}

async fn offline_downloads(g: &Bound<'_>) -> Result<(u16, Value), Fail> {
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

async fn stop_task(g: &Bound<'_>, task_id: &str) -> Result<(), Fail> {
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

async fn offline_remove(g: &Bound<'_>, body: &Value) -> Result<(u16, Value), Fail> {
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

async fn offline_cancel(g: &Bound<'_>, body: &Value) -> Result<(u16, Value), Fail> {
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

#[cfg(test)]
#[path = "safety_tests.rs"]
mod safety_tests;
