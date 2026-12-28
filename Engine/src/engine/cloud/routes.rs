use super::api::{self, Tracked, LEGACY_YUN_DOWNLOADS_FOLDER, YUN_DOWNLOADS_FOLDER};
use super::bitrate::{self, FolderKind};
use super::http::{form, Req, BROWSER_UA};
use super::safety::{self, fail};
use super::{jsv, Abort, Cloud, CloudError, Ctx};
use crate::engine::Shared;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use futures::future::{BoxFuture, FutureExt, Shared as SharedFuture};
use http::{StatusCode, Uri};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub struct Out {
    pub status: u16,
    pub body: Value,
    pub retry_after: Option<String>,
}

fn out(status: u16, body: Value) -> Out {
    Out {
        status,
        body,
        retry_after: None,
    }
}
fn ok(body: Value) -> Out {
    out(200, body)
}
fn error(status: u16, message: &str) -> Out {
    out(status, json!({ "error": message }))
}

type Query = HashMap<String, String>;

fn parse_query(uri: &Uri) -> Query {
    let mut q: HashMap<String, Vec<String>> = HashMap::new();
    if let Some(raw) = uri.query() {
        for (k, v) in url::form_urlencoded::parse(raw.as_bytes()) {
            q.entry(k.into_owned()).or_default().push(v.into_owned());
        }
    }

    q.into_iter().map(|(k, v)| (k, v.join(","))).collect()
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Route {
    SaveFile,
    AuthStatus,
    Storage,
    QrToken,
    QrStatus,
    OfflineAdd,
    OfflineTasks,
    OfflineLookup,
    OfflineCancel,
    OfflineDownloads,
    OfflineRemove,
    YunList,
    FolderBitrate,
    FolderSize,
    FileBitrate,
    Delete,
}

impl Route {
    fn is_qr(self) -> bool {
        matches!(self, Route::QrToken | Route::QrStatus)
    }
}

pub fn routes() -> Router<Shared> {
    fn r(route: Route, method: &str) -> axum::routing::MethodRouter<Shared> {
        let h = move |State(engine): State<Shared>, uri: Uri, body: Bytes| async move {
            respond(handle(super::cloud(&engine), route, &uri, body).await)
        };
        let m = if method == "POST" { post(h) } else { get(h) };

        m.fallback(crate::engine::unknown_route)
    }
    Router::new()
        .route("/api/115/save-file", r(Route::SaveFile, "POST"))
        .route("/api/115/auth-status", r(Route::AuthStatus, "GET"))
        .route("/api/115/storage", r(Route::Storage, "GET"))
        .route("/api/115/qr/token", r(Route::QrToken, "GET"))
        .route("/api/115/qr/status", r(Route::QrStatus, "GET"))
        .route("/api/115/offline-add", r(Route::OfflineAdd, "POST"))
        .route("/api/115/offline-tasks", r(Route::OfflineTasks, "GET"))
        .route("/api/115/offline-lookup", r(Route::OfflineLookup, "GET"))
        .route("/api/115/offline-cancel", r(Route::OfflineCancel, "POST"))
        .route(
            "/api/115/offline-downloads",
            r(Route::OfflineDownloads, "GET"),
        )
        .route("/api/115/offline-remove", r(Route::OfflineRemove, "POST"))
        .route("/api/115/yun-list", r(Route::YunList, "GET"))
        .route("/api/115/folder-bitrate", r(Route::FolderBitrate, "GET"))
        .route("/api/115/folder-size", r(Route::FolderSize, "GET"))
        .route("/api/115/file-bitrate", r(Route::FileBitrate, "GET"))
        .route("/api/115/delete", r(Route::Delete, "POST"))
}

pub fn respond(o: Out) -> Response {
    let mut b = Response::builder()
        .status(StatusCode::from_u16(o.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        .header(
            http::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        );
    if let Some(r) = &o.retry_after {
        b = b.header(http::header::RETRY_AFTER, r.as_str());
    }
    b.body(Body::from(serde_json::to_vec(&o.body).unwrap_or_default()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

struct CloseGuard(Arc<Abort>, bool);
impl Drop for CloseGuard {
    fn drop(&mut self) {
        if !self.1 {
            self.0.trigger("Save lookup disconnected.");
        }
    }
}

pub async fn handle(cloud: Arc<Cloud>, route: Route, uri: &Uri, raw: Bytes) -> Out {
    let body = if raw.iter().all(u8::is_ascii_whitespace) {
        Value::Object(Map::new())
    } else {
        match serde_json::from_slice::<Value>(&raw) {
            Ok(v @ (Value::Object(_) | Value::Array(_))) => v,
            _ => return error(400, "Invalid JSON request body"),
        }
    };
    let query = parse_query(uri);

    let mut owner: Option<String> = None;

    let mut account: Option<String> = None;
    if !route.is_qr() {
        let auth = match cloud.read_latest(&Ctx::default()).await {
            Ok(auth) => auth,
            Err(e) => return error(e.status.unwrap_or(503), &e.message),
        };
        let supplied = body.get("cloudSession");
        if jsv::truthy(supplied) && supplied != Some(&Value::String(auth.session.clone())) {
            return out(
                409,
                json!({ "error": "Cloud account changed. Refresh Cloud and confirm again.", "session": auth.session }),
            );
        }
        account = crate::engine::subtitles::account(&auth).ok();
        owner = Some(auth.session);
    }

    let local = saved_listing(route, &query);
    let result = if !local && cloud.gate.remaining_ms() > 0 {
        let failure = cloud.gate.error();
        Out {
            status: 429,
            body: json!({ "error": failure.message }),
            retry_after: failure.retry_after,
        }
    } else {
        let ctx = Ctx {
            owner: owner.clone(),
        };
        let abort = Arc::new(Abort::default());
        let mut guard = CloseGuard(abort.clone(), false);

        let task = tokio::spawn(run(cloud.clone(), route, ctx, query, body, abort));
        let mut result = task.await.unwrap_or_else(|e| error(500, &e.to_string()));
        guard.1 = true;

        if !local
            && cloud.gate.remaining_ms() > 0
            && (result.status >= 400 || result.body.get("ok") == Some(&Value::Bool(false)))
        {
            let failure = cloud.gate.error();
            result = Out {
                status: 429,
                body: json!({ "error": failure.message }),
                retry_after: failure.retry_after,
            };
        }
        result
    };
    let Some(owner) = owner else { return result };
    let current = cloud.current_session();
    if current.as_ref() != Some(&owner) {
        return Out {
            status: 409,
            body: json!({ "error": "Cloud account changed. Refresh Cloud.", "session": current }),
            retry_after: result.retry_after,
        };
    }
    let mut result = result;
    if let Some(obj) = result.body.as_object_mut() {
        obj.insert("session".into(), json!(owner));
        if let Some(account) = account {
            obj.insert("account".into(), json!(account));
        }
    }
    result
}

async fn run(
    cloud: Arc<Cloud>,
    route: Route,
    ctx: Ctx,
    q: Query,
    body: Value,
    abort: Arc<Abort>,
) -> Out {
    match route {
        Route::SaveFile => save_file(&cloud, &ctx, &body, &abort).await,
        Route::AuthStatus => auth_status(&cloud, &ctx).await,
        Route::Storage => catch_status(storage(&cloud, &ctx).await),
        Route::QrToken => qr_token(&cloud).await,
        Route::QrStatus => qr_status(&cloud, &q).await,
        Route::OfflineAdd => offline_add(&cloud, &ctx, &body).await,
        Route::OfflineTasks => offline_tasks(&cloud, &ctx).await,
        Route::OfflineLookup => catch_500(offline_lookup(&cloud, &ctx, &q).await),
        Route::OfflineCancel => offline_cancel(&cloud, &ctx, &body).await,
        Route::OfflineDownloads => catch_500(offline_downloads(&cloud, &ctx).await),
        Route::OfflineRemove => catch_status(offline_remove(&cloud, &ctx, &body).await),
        Route::YunList if saved_listing(route, &q) => catch_500(yun_list_saved(&cloud, &ctx).await),
        Route::YunList => catch_500(yun_list(&cloud, &ctx, &q).await),
        Route::FolderBitrate => catch_500(folder_bitrate(&cloud, &ctx, &q).await),
        Route::FolderSize => catch_status(folder_size(&cloud, &ctx, &q).await),
        Route::FileBitrate => catch_500(file_bitrate(&cloud, &ctx, &q).await),
        Route::Delete => catch_500(delete(&cloud, &ctx, &body).await),
    }
}

fn saved_listing(route: Route, query: &Query) -> bool {
    matches!(route, Route::YunList) && query.get("saved").map(String::as_str) == Some("1")
}

fn catch_500(result: Result<Out, CloudError>) -> Out {
    result.unwrap_or_else(|e| error(500, &e.message))
}

fn catch_status(result: Result<Out, CloudError>) -> Out {
    result.unwrap_or_else(|e| error(e.status.unwrap_or(502), &e.message))
}

static SHARE_CODE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"/s/([a-zA-Z0-9]{5,32})(?:[^a-zA-Z0-9]|$)").unwrap());
static PASSWORD: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[?&]password=([a-zA-Z0-9]{1,16})(?:[^a-zA-Z0-9]|$)").unwrap());
static FID_IN_URL: Lazy<Regex> = Lazy::new(|| Regex::new(r"[?&]fid=([0-9]+)").unwrap());
static CID_IN_URL: Lazy<Regex> = Lazy::new(|| Regex::new(r"[?&]cid=([0-9]+)").unwrap());

pub fn parse_share_link(link: &str) -> (String, String) {
    let raw = link.trim();
    if raw.is_empty() || raw.encode_utf16().count() > 2048 {
        return (String::new(), String::new());
    }
    let Some(share) = SHARE_CODE.captures(raw) else {
        return (String::new(), String::new());
    };
    let pass = PASSWORD
        .captures(raw)
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    (share[1].to_string(), pass)
}

const SHARE_UNCERTAIN: &str = "115 did not confirm the save. It may already be in your 115 downloads folder; check Cloud before trying again.";
const SHARE_UNCERTAIN_MS: i64 = 10 * 60 * 1000;

fn share_uncertain(cloud: &Cloud, key: &str) -> bool {
    let now = cloud.now();
    let mut s = cloud.state.lock();
    s.uncertain_shares
        .retain(|_, at| now - *at < SHARE_UNCERTAIN_MS);
    s.uncertain_shares.contains_key(key)
}

fn mark_share_uncertain(cloud: &Cloud, key: &str) {
    let now = cloud.now();
    cloud
        .state
        .lock()
        .uncertain_shares
        .insert(key.to_string(), now);
}

async fn save_file(cloud: &Arc<Cloud>, ctx: &Ctx, body: &Value, abort: &Abort) -> Out {
    let result = save_file_inner(cloud, ctx, body, abort).await;
    match result {
        Ok(o) => o,
        Err(err) => {
            if abort.aborted() {
                return error(499, &err.message);
            }
            let status = err
                .status
                .filter(|s| (400..=599).contains(s))
                .unwrap_or(502);
            let message = if err.timed_out() {
                "115 did not answer the file lookup in time. No save was submitted.".to_string()
            } else if status == 429 {
                "115 is rate-limiting requests. Please wait before trying again.".to_string()
            } else {
                err.message.clone()
            };
            crate::log::log(format!("[115 share save] {message}"));
            error(status, &message)
        }
    }
}

async fn save_file_inner(
    cloud: &Arc<Cloud>,
    ctx: &Ctx,
    body: &Value,
    abort: &Abort,
) -> Result<Out, CloudError> {
    let url = body.get("url");
    if !jsv::truthy(url) {
        return Ok(error(400, "Share URL is required."));
    }
    let url = jsv::string(url);
    let filename = body.get("filename");

    let identity_task = {
        let (engine, body, release) = (cloud.engine.upgrade(), body.clone(), jsv::string(filename));
        tokio::spawn(async move {
            match engine {
                Some(engine) => {
                    crate::engine::cloud_posters::save_identity(&engine, &body, &release).await
                }
                None => None,
            }
        })
    };

    let (share_code, receive_code) = parse_share_link(&url);
    if share_code.is_empty() || receive_code.is_empty() {
        return Ok(error(
            400,
            "Could not parse 115 share code / password from the link.",
        ));
    }
    let ck = cloud.read_latest(ctx).await?;
    if !ck.ok() {
        return Ok(error(
            401,
            &format!(
                "115 login unavailable ({}). Open 115Chrome and sign in, then try again.",
                ck.cookies.error
            ),
        ));
    }
    let cookie = ck.header().to_string();
    let recv_headers = vec![
        ("User-Agent".to_string(), BROWSER_UA.to_string()),
        ("Cookie".into(), cookie.clone()),
        ("Referer".into(), "https://115.com/".into()),
        ("Accept".into(), "application/json, text/plain, */*".into()),
        (
            "Content-Type".into(),
            "application/x-www-form-urlencoded".into(),
        ),
    ];
    let owner = ck.session.clone();
    let receive_one = |file_id: String, label: String| {
        let recv_headers = recv_headers.clone();
        let (share_code, receive_code, cookie) =
            (share_code.clone(), receive_code.clone(), cookie.clone());
        let uncertain_key = format!("{owner}:{share_code}:{file_id}");
        async move {
            abort.check()?;

            if share_uncertain(cloud, &uncertain_key) {
                return Ok(error(409, SHARE_UNCERTAIN));
            }

            let (save_cid, before) = cloud
                .resolve_and_list_folder(ctx, &cookie, YUN_DOWNLOADS_FOLDER, None, Some(50))
                .await?;
            let before_ids = before
                .items
                .iter()
                .map(|i| safety::normalize_item(i, &save_cid).map(|i| i.id))
                .collect::<Result<Vec<_>, _>>()?;
            let post = form(&[
                ("share_code", share_code),
                ("receive_code", receive_code),
                ("file_id", file_id),
                ("cid", save_cid.clone()),
            ]);
            abort.check()?;
            let sent = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let request = Req::post("https://webapi.115.com/share/receive", post, 15000)
                .headers(recv_headers)
                .track_dispatch(sent.clone());
            let r = match cloud.send_unless_aborted(ctx, request, abort).await {
                Ok(r) => r,

                Err(e) if sent.load(std::sync::atomic::Ordering::SeqCst) => {
                    mark_share_uncertain(cloud, &uncertain_key);
                    if abort.aborted() {
                        return Err(e);
                    }
                    return Ok(error(502, SHARE_UNCERTAIN));
                }
                Err(e) if abort.aborted() => return Err(e),
                Err(e) => return Ok(error(502, &format!("Save request failed: {}", e.message))),
            };

            if !r.data.is_object() {
                mark_share_uncertain(cloud, &uncertain_key);
                return Ok(error(502, SHARE_UNCERTAIN));
            }
            let d = r.body_or_empty();
            if safety::successful(&d) {
                let received = api::received_id(&d);
                let cleanup_unneeded = !received.is_empty() && before_ids.contains(&received);
                let identity = identity_task.await.ok().flatten();
                let subtitle_warning = if !cleanup_unneeded {
                    let save_key = super::session::random_uuid();
                    crate::engine::cloud_posters::remember_save(
                        cloud,
                        ctx,
                        &save_key,
                        "",
                        &save_cid,
                        &label,
                        before_ids.clone(),
                        identity.as_ref(),
                    )
                    .await;
                    crate::engine::subtitles::enqueue(
                        cloud,
                        ctx,
                        "",
                        &save_cid,
                        &label,
                        before_ids,
                        identity.as_ref(),
                        Some(&save_key),
                    )
                    .await
                    .err()
                } else {
                    None
                };
                return Ok(ok(
                    json!({ "success": true, "subtitleWarning": subtitle_warning, "identity": identity, "message": format!("Saved \"{label}\" to your 115 cloud downloads folder"), "fileId": null, "parentCid": save_cid, "cleanupUnneeded": cleanup_unneeded, "cleanupPreserved": !cleanup_unneeded, "warning": if cleanup_unneeded { "" } else { "Cloud files were preserved; select them in Cloud to move them to Recycle Bin." } }),
                ));
            }
            let detail = if jsv::truthy(d.get("error")) {
                jsv::string(d.get("error"))
            } else if d.get("errno").is_some() {
                format!("errno {}", jsv::string(d.get("errno")))
            } else {
                "unknown".into()
            };
            cloud.invalidate_folder_cid(ctx, &cookie, YUN_DOWNLOADS_FOLDER, Some(&save_cid));
            Ok(error(500, &format!("115 rejected the save ({detail}).")))
        }
    };

    let fid = FID_IN_URL.captures(&url).map(|c| c[1].to_string());
    let cid = CID_IN_URL.captures(&url).map(|c| c[1].to_string());
    if let Some(exact) = fid.clone().or(cid) {
        let kind = if fid.is_some() { "file" } else { "folder" };
        if jsv::truthy(body.get("dryRun")) {
            let item = if jsv::truthy(filename) {
                filename.cloned().unwrap_or(Value::Null)
            } else {
                json!(format!("(by {kind} id)"))
            };
            return Ok(ok(
                json!({ "success": true, "dryRun": true, "item": item, "id": exact, "kind": kind, "viaId": true }),
            ));
        }
        let label = if jsv::truthy(filename) {
            jsv::string(filename)
        } else {
            kind.to_string()
        };
        return receive_one(exact, label).await;
    }
    let target = super::share_lookup::find_share_file(
        |params, timeout| {
            let headers = recv_headers.clone();
            async move {
                let request = Req {
                    query: params,
                    headers,
                    ..Req::get(
                        "https://webapi.115.com/share/search",
                        timeout.as_millis() as u64,
                    )
                };
                tokio::select! {
                    result = cloud.send(ctx, request) => result.map(|r| r.data),
                    reason = abort.wait() => Err(reason),
                }
            }
        },
        &share_code,
        &receive_code,
        &jsv::string_or_empty(filename),
        abort,
        || cloud.now(),
    )
    .await?;
    if jsv::truthy(body.get("dryRun")) {
        return Ok(ok(
            json!({ "success": true, "dryRun": true, "file": target.name, "fid": target.fid }),
        ));
    }
    receive_one(target.fid, jsv::string(Some(&target.name))).await
}

async fn auth_status(cloud: &Arc<Cloud>, ctx: &Ctx) -> Out {
    let ck = match cloud.read_latest(ctx).await {
        Ok(ck) => ck,
        Err(e) => return error(e.status.unwrap_or(500), &e.message),
    };
    if !ck.ok() {
        return ok(json!({ "ok": false, "error": ck.cookies.error }));
    }

    match cloud.get_offline_sign(ctx, ck.header(), 5000, true).await {
        Err(e) => out(
            if e.is_cooldown() { 429 } else { 502 },
            json!({ "ok": false, "error": e.message }),
        ),
        Ok(None) => ok(
            json!({ "ok": false, "error": "Cookies present but failed to obtain offline sign (likely expired)" }),
        ),
        Ok(Some(_)) => ok(
            json!({ "ok": true, "session": ck.session, "names": ck.cookies.cookies.keys().collect::<Vec<_>>() }),
        ),
    }
}

pub(super) fn parse_storage(body: &Value) -> Result<Value, CloudError> {
    let invalid = || fail("115 storage information is unavailable", 502);
    if body.get("state") != Some(&Value::Bool(true)) {
        return Err(invalid());
    }
    let space = &body["data"]["space_info"];
    let bytes = |key: &str| -> Result<u64, CloudError> {
        let raw = &space[key]["size"];
        let n = raw
            .as_u64()
            .or_else(|| raw.as_str().and_then(|s| s.parse().ok()))
            .ok_or_else(invalid)?;
        if n > 9_007_199_254_740_991 {
            return Err(invalid());
        }
        Ok(n)
    };
    let (total, used, remaining) = (bytes("all_total")?, bytes("all_use")?, bytes("all_remain")?);
    if total == 0 || remaining > total {
        return Err(invalid());
    }
    Ok(json!({ "totalBytes": total, "usedBytes": used, "remainingBytes": remaining }))
}

async fn storage(cloud: &Arc<Cloud>, ctx: &Ctx) -> Result<Out, CloudError> {
    let ck = cloud.read_latest(ctx).await?;
    if !ck.ok() {
        return Err(fail("Please sign in to 115", 401));
    }
    let response = cloud
        .send(
            ctx,
            Req::get("https://webapi.115.com/files/index_info", 12000)
                .query(&[("count_space_nums", "0".into())])
                .headers(cloud.headers(ctx, ck.header(), false)?),
        )
        .await?;
    Ok(ok(
        json!({ "ok": true, "session": ck.session, "storage": parse_storage(&response.data)? }),
    ))
}

type Exchange = SharedFuture<BoxFuture<'static, Result<Value, CloudError>>>;

static QR_COMMIT: Lazy<tokio::sync::Mutex<()>> = Lazy::new(|| tokio::sync::Mutex::new(()));

pub struct QrAttempt {
    uid: String,
    time: String,
    sign: String,
    generation: u64,
    exchange: Mutex<(u64, Option<(u64, Exchange)>)>,
    written: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
pub struct QrState {
    generation: u64,
    attempt: Option<Arc<QrAttempt>>,
}

fn qr_current(cloud: &Cloud, attempt: &Arc<QrAttempt>) -> bool {
    let s = cloud.qr.lock();
    s.attempt.as_ref().is_some_and(|a| Arc::ptr_eq(a, attempt))
        && attempt.generation == s.generation
}

async fn qr_token(cloud: &Arc<Cloud>) -> Out {
    let generation = {
        let _commit = QR_COMMIT.lock().await;
        let mut s = cloud.qr.lock();
        s.generation += 1;
        s.attempt = None;
        s.generation
    };
    let result: Result<Out, CloudError> = async {
        let r = cloud
            .send(
                &Ctx::default(),
                Req::get("https://qrcodeapi.115.com/api/1.0/web/1.0/token/", 8000),
            )
            .await?;
        let data = r
            .data
            .get("data")
            .filter(|d| jsv::truthy(Some(d)))
            .ok_or_else(|| CloudError::plain("Invalid token response"))?
            .clone();
        let (uid, time, sign) = (data.get("uid"), data.get("time"), data.get("sign"));
        let mut s = cloud.qr.lock();
        if !jsv::truthy(uid)
            || !jsv::truthy(time)
            || !jsv::truthy(sign)
            || generation != s.generation
        {
            return Err(fail(
                "QR login superseded or invalid. Request a new code.",
                409,
            ));
        }
        s.attempt = Some(Arc::new(QrAttempt {
            uid: jsv::string(uid),
            time: jsv::string(time),
            sign: jsv::string(sign),
            generation,
            exchange: Mutex::new((0, None)),
            written: Default::default(),
        }));
        drop(s);
        let qrcode_url = if jsv::truthy(data.get("qrcode")) {
            data["qrcode"].clone()
        } else {
            json!(format!(
                "https://115.com/?ct=login&ac=qrcode&v=2&uid={}&time={}&sign={}",
                jsv::string(uid),
                jsv::string(time),
                jsv::string(sign)
            ))
        };
        Ok(ok(
            json!({ "ok": true, "uid": uid, "time": time, "sign": sign, "qrcodeUrl": qrcode_url }),
        ))
    }
    .await;
    result.unwrap_or_else(|e| {
        crate::log::log(format!("Error in /api/115/qr/token: {}", e.message));
        out(
            e.status.unwrap_or(502),
            json!({ "ok": false, "error": e.message }),
        )
    })
}

static SET_COOKIE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^([^=;\s]+)=([^;]+)").unwrap());

async fn qr_status(cloud: &Arc<Cloud>, q: &Query) -> Out {
    let attempt = cloud.qr.lock().attempt.clone();
    let result: Result<Out, CloudError> = async {
        let valid = attempt
            .as_ref()
            .filter(|a| qr_current(cloud, a))
            .filter(|a| {
                [("uid", &a.uid), ("time", &a.time), ("sign", &a.sign)]
                    .iter()
                    .all(|(k, v)| q.get(*k).map(String::as_str).unwrap_or("") == v.as_str())
            });
        let Some(attempt) = valid.cloned() else {
            return Err(fail(
                "QR login expired or superseded. Request a new code.",
                409,
            ));
        };
        let r = cloud
            .send(
                &Ctx::default(),
                Req::get("https://qrcodeapi.115.com/get/status/", 8000).query(&[
                    ("uid", attempt.uid.clone()),
                    ("time", attempt.time.clone()),
                    ("sign", attempt.sign.clone()),
                    ("_", cloud.now().to_string()),
                ]),
            )
            .await?;
        if !qr_current(cloud, &attempt) {
            return Err(fail("QR login was superseded.", 409));
        }
        let raw_status = r
            .data
            .get("data")
            .and_then(|d| d.get("status"))
            .filter(|v| !v.is_null());
        let status = raw_status.map(|v| jsv::number(Some(v))).unwrap_or(-2.0);
        if status != 2.0 {
            let mut body = json!({ "ok": true, "status": jsv::num(status) });
            if let Some(msg) = r.data.get("msg") {
                body["msg"] = msg.clone();
            }
            return Ok(ok(body));
        }

        let (exchange_id, exchange) = {
            let mut slot = attempt.exchange.lock();
            if let Some((id, existing)) = &slot.1 {
                (*id, existing.clone())
            } else {
                slot.0 += 1;
                let id = slot.0;
                let (cloud, attempt) = (cloud.clone(), attempt.clone());
                let task = tokio::spawn(async move { qr_exchange(&cloud, &attempt).await });
                let shared = async move {
                    task.await
                        .unwrap_or_else(|e| Err(CloudError::plain(e.to_string())))
                }
                .boxed()
                .shared();
                slot.1 = Some((id, shared.clone()));
                (id, shared)
            }
        };
        match exchange.await {
            Ok(value) => Ok(ok(value)),
            Err(error) => {
                if !attempt.written.load(std::sync::atomic::Ordering::SeqCst) {
                    let mut slot = attempt.exchange.lock();
                    if slot.1.as_ref().is_some_and(|(id, _)| *id == exchange_id) {
                        slot.1 = None;
                    }
                }
                Err(error)
            }
        }
    }
    .await;
    result.unwrap_or_else(|e| {
        out(
            e.status.unwrap_or(502),
            json!({ "ok": false, "error": e.message }),
        )
    })
}

async fn qr_exchange(cloud: &Arc<Cloud>, attempt: &Arc<QrAttempt>) -> Result<Value, CloudError> {
    let unowned = Ctx::default();
    let login = cloud
        .send(
            &unowned,
            Req::post(
                "https://passportapi.115.com/app/1.0/web/1.0/login/qrcode/",
                form(&[("account", attempt.uid.clone()), ("app", "web".into())]),
                10000,
            ),
        )
        .await?;
    if !qr_current(cloud, attempt) {
        return Err(fail("QR login was superseded.", 409));
    }
    let mut cookies = Map::new();
    for value in &login.set_cookie {
        if let Some(m) = SET_COOKIE.captures(value) {
            cookies.insert(m[1].to_string(), json!(m[2].to_string()));
        }
    }

    let clean = super::cookies::validate(&cookies).map_err(CloudError::plain)?;
    let cookie_header = super::cookies::header(&clean);

    let headers = vec![
        ("Cookie".to_string(), cookie_header.clone()),
        ("Referer".into(), "https://115.com/".into()),
        ("Accept".into(), "application/json".into()),
    ];
    let verified = cloud
        .send(
            &unowned,
            Req::get("https://115.com/?ct=offline&ac=space", 12000).headers(headers),
        )
        .await?;
    let body = &verified.data;
    let has_status = body.is_object()
        && ["state", "success", "errno", "errNo", "code"]
            .iter()
            .any(|k| body.get(*k).is_some());
    let data = body.get("data");
    let sign = jsv::first_truthy(&[data.and_then(|d| d.get("sign")), body.get("sign")]);
    let time = jsv::first_truthy(&[data.and_then(|d| d.get("time")), body.get("time")]);
    if !jsv::truthy(Some(body))
        || (has_status && !safety::successful(body))
        || sign.is_none()
        || time.is_none()
    {
        return Err(fail(
            "115 did not authenticate the new login. Request a new QR code.",
            401,
        ));
    }

    let _commit = QR_COMMIT.lock().await;
    if !qr_current(cloud, attempt) {
        return Err(fail("QR login was superseded.", 409));
    }
    let file = cloud.setup.cookies_file.clone();
    let write = clean.clone();

    tokio::task::spawn_blocking(move || super::cookies::write(&write, &file))
        .await
        .map_err(|e| CloudError::plain(e.to_string()))?
        .map_err(CloudError::plain)?;
    attempt
        .written
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let auth = cloud.read_latest(&unowned).await?;
    if !qr_current(cloud, attempt) || !auth.ok() || auth.header() != cookie_header {
        return Err(fail(
            "Cloud login changed. Refresh Cloud before continuing.",
            409,
        ));
    }
    Ok(json!({ "ok": true, "status": 2, "authenticated": true, "session": auth.session }))
}

static DUPLICATE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)任务已存在|重复|duplicate|already exists").unwrap());
static ALREADY_GONE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)not\s*found|not\s*exist|deleted|cancelled|canceled|不存在|已删除").unwrap()
});

async fn offline_sign(cloud: &Cloud, ctx: &Ctx, cookie: &str) -> Result<api::Sign, CloudError> {
    cloud
        .get_offline_sign(ctx, cookie, 120_000, false)
        .await?
        .ok_or_else(|| fail("Could not obtain the 115 offline token.", 502))
}

fn login_unavailable(reason: &str) -> String {
    format!("115 login unavailable ({reason}). Open 115Chrome and sign in.")
}

fn detail_of(data: &Value, fallback: &str) -> String {
    let v = jsv::first_truthy(&[
        data.get("error_msg"),
        data.get("error"),
        data.get("message"),
    ]);
    if v.is_some() {
        jsv::string(v)
    } else {
        fallback.to_string()
    }
}

async fn offline_add(cloud: &Arc<Cloud>, ctx: &Ctx, body: &Value) -> Out {
    catch_status(
        async {
            let normalized = match api::normalize_magnet(body.get("magnet"), body.get("title"))? {
                Ok(n) => n,
                Err(message) => return Ok(error(400, message)),
            };
            let ck = cloud.read_latest(ctx).await?;
            if !ck.ok() {
                return Ok(error(401, "Sign in to 115 before saving."));
            }
            let cookie = ck.header().to_string();
            let owner = cloud.key(ctx, &cookie)?;
            let supplied =
                Some(jsv::string_if_truthy(body.get("operationId"))).filter(|s| !s.is_empty());
            let (c, x, k, title, o) = (
                cloud.clone(),
                ctx.clone(),
                cookie.clone(),
                body.get("title").cloned(),
                owner.clone(),
            );

            let subtitle_identity = {
                let (engine, body, release) = (
                    cloud.engine.upgrade(),
                    body.clone(),
                    jsv::string(body.get("title")),
                );
                tokio::spawn(async move {
                    match engine {
                        Some(engine) => {
                            crate::engine::cloud_posters::save_identity(&engine, &body, &release)
                                .await
                        }
                        None => None,
                    }
                })
            };
            let hash = normalized.hash.clone();
            let result = cloud
                .saves
                .submit(&owner, supplied, &hash, move |op| {
                    add_work(c, x, k, normalized, title, o, op, subtitle_identity).boxed()
                })
                .await?;
            cloud.key(ctx, &cookie)?;
            Ok(ok(result))
        }
        .await,
    )
}

async fn completed_files_present(
    cloud: &Cloud,
    ctx: &Ctx,
    cookie: &str,
    task: &Value,
) -> Result<bool, CloudError> {
    let parent = safety::id(task.get("wp_path_id"), false)?;
    let root_id = api::task_file_id(task);
    if root_id.is_empty() {
        let name = api::root_name(task);
        if name.is_empty() {
            return Err(fail("115's completed task has no verifiable destination. Check the old task in 115 before saving again.", 409));
        }
        return Ok(cloud
            .find_item_by_name(ctx, cookie, &parent, &name)
            .await?
            .is_some());
    }
    safety::id_str(&root_id, false)?;
    let listing = cloud
        .list_folder_items(ctx, cookie, &parent, None, Some(50))
        .await?;
    let items = listing
        .items
        .iter()
        .map(|row| safety::normalize_item(row, &parent))
        .collect::<Result<Vec<_>, _>>()?;
    if items.iter().any(|item| item.id == root_id) {
        return Ok(true);
    }
    if let Some(engine) = cloud.engine.upgrade() {
        if let Some(folder) = crate::engine::subtitles::organized_download_root(
            &engine,
            ctx,
            &api::task_hash(task),
            &parent,
            &root_id,
        )
        .await
        .map_err(CloudError::plain)?
        {
            if items.iter().any(|item| item.is_folder && item.id == folder) {
                let children = cloud
                    .list_folder_items(ctx, cookie, &folder, None, Some(50))
                    .await?;
                let children = children
                    .items
                    .iter()
                    .map(|row| safety::normalize_item(row, &folder))
                    .collect::<Result<Vec<_>, _>>()?;
                return Ok(children.iter().any(|item| item.id == root_id));
            }
        }
    }
    Ok(false)
}

async fn prepare_existing_download(
    cloud: &Cloud,
    ctx: &Ctx,
    cookie: &str,
    hash: &str,
    existing: Option<Value>,
    op: &super::save_ops::Operation,
) -> Result<Option<Value>, CloudError> {
    let Some(task) = existing else {
        return Ok(None);
    };
    if api::remote_failed(&task) {
        return Err(fail(
            "115's previous download failed. Remove it from Downloads in 115 before saving again.",
            409,
        ));
    }
    if !api::remote_done(&task) || completed_files_present(cloud, ctx, cookie, &task).await? {
        return Ok(Some(task));
    }
    let generation = api::task_fingerprint(&task).ok_or_else(|| fail("115 still lists an old completed download, but its files are missing. Remove the old task in 115 before saving again.", 409))?;
    let latest = cloud.fetch_offline_task_list(ctx, cookie, true).await?;
    let Some(current) = api::find_task_by_hash(&latest, hash) else {
        return Ok(None);
    };
    if api::task_fingerprint(current).as_ref() != Some(&generation)
        || api::task_file_id(current) != api::task_file_id(&task)
        || !api::remote_done(current)
        || api::remote_failed(current)
    {
        return Err(fail("The previous 115 task changed while checking its files. Refresh Cloud before saving again.", 409));
    }
    if completed_files_present(cloud, ctx, cookie, current).await? {
        return Ok(Some(current.clone()));
    }
    let st = offline_sign(cloud, ctx, cookie).await?;
    let dispatched = Arc::new(std::sync::atomic::AtomicBool::new(false));
    op.lock().state = "submitting".into();
    let result = cloud
        .send(
            ctx,
            Req::post(
                "https://115.com/web/lixian/?ct=lixian&ac=task_del",
                form(&[
                    ("hash[0]", api::provider_task_hash(hash)),
                    ("sign", jsv::string(Some(&st.sign))),
                    ("time", jsv::string(Some(&st.time))),
                    ("flag", "0".into()),
                ]),
                15000,
            )
            .headers(cloud.headers(ctx, cookie, true)?)
            .track_dispatch(dispatched.clone()),
        )
        .await;
    cloud.key(ctx, cookie)?;
    match result {
        Err(error) if !dispatched.load(std::sync::atomic::Ordering::SeqCst) => {
            op.lock().state = "preparing".into();
            return Err(error);
        }
        Ok(response)
            if response.data.get("state") == Some(&Value::Bool(false))
                && !ALREADY_GONE.is_match(&detail_of(&response.data, "unknown")) =>
        {
            op.lock().state = "preparing".into();
            return Err(fail(
                "115 refused to clear the stale completed task. No new download was submitted.",
                502,
            ));
        }
        _ => {}
    }
    cloud.clear_task_list_cache();
    let after = cloud.fetch_offline_task_list(ctx, cookie, true).await?;
    if api::find_task_by_hash(&after, hash).is_some() {
        return Err(fail("115 has not confirmed removal of the stale task. Check Downloads in 115 before trying again.", 502));
    }
    op.lock().state = "preparing".into();
    let mut state = cloud.state.lock();
    state.remove_task(hash);
    state.progress_seen.remove(hash);
    Ok(None)
}

async fn add_work(
    cloud: Arc<Cloud>,
    ctx: Ctx,
    cookie: String,
    normalized: api::Normalized,
    title: Option<Value>,
    owner: String,
    op: super::save_ops::Operation,
    subtitle_identity: tokio::task::JoinHandle<Option<Value>>,
) -> Result<Value, CloudError> {
    let hash = normalized.hash.clone();
    let before = cloud.fetch_offline_task_list(&ctx, &cookie, true).await?;
    cloud.key(&ctx, &cookie)?;
    let existing = prepare_existing_download(
        &cloud,
        &ctx,
        &cookie,
        &hash,
        api::find_task_by_hash(&before, &hash).cloned(),
        &op,
    )
    .await?;
    let mut folder_cid = existing
        .as_ref()
        .and_then(|e| e.get("wp_path_id"))
        .filter(|v| jsv::truthy(Some(v)))
        .cloned()
        .unwrap_or(Value::Null);
    let mut duplicate = existing.is_some();
    let mut data = existing.unwrap_or_else(|| json!({}));
    if !duplicate {
        let st = offline_sign(&cloud, &ctx, &cookie).await?;
        let folder = cloud
            .get_folder_cid(&ctx, &cookie, YUN_DOWNLOADS_FOLDER)
            .await?;
        cloud.key(&ctx, &cookie)?;
        folder_cid = json!(folder);
        op.lock().state = "submitting".into();

        let dispatched = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sent = async {
            let request = Req::post(
                "https://115.com/web/lixian/?ct=lixian&ac=add_task_url",
                form(&[
                    ("url", normalized.magnet.clone()),
                    ("sign", jsv::string(Some(&st.sign))),
                    ("time", jsv::string(Some(&st.time))),
                    ("wp_path_id", jsv::string(Some(&folder_cid))),
                ]),
                15000,
            )
            .headers(cloud.headers(&ctx, &cookie, true)?)
            .track_dispatch(dispatched.clone());
            cloud.send(&ctx, request).await
        }
        .await;
        match sent {
            Ok(r) => {
                cloud.key(&ctx, &cookie)?;
                data = r.body_or_empty();
            }

            Err(error) if !dispatched.load(std::sync::atomic::Ordering::SeqCst) => {
                op.lock().state = "rejected".into();
                return Err(error);
            }
            Err(_) => {
                cloud.key(&ctx, &cookie)?;
                op.lock().state = "uncertain".into();
                return Ok(
                    json!({ "success": false, "uncertain": true, "hash": hash, "error": "115 did not confirm the save. It may already exist in Cloud. Check Cloud before trying again." }),
                );
            }
        }
        if !safety::successful(&data) {
            let detail = detail_of(&data, "unknown response");
            duplicate = DUPLICATE.is_match(&detail);
            if !duplicate {
                let state = if data.get("state") == Some(&Value::Bool(false)) {
                    "rejected"
                } else {
                    "uncertain"
                };
                if state == "rejected" {
                    cloud.invalidate_folder_cid(&ctx, &cookie, YUN_DOWNLOADS_FOLDER, Some(&folder));
                }
                op.lock().state = state.into();
                let message = if state == "uncertain" {
                    "115 returned an unconfirmed save result. Check Cloud before trying again."
                        .to_string()
                } else {
                    format!("115 rejected the save ({detail}).")
                };
                return Ok(
                    json!({ "success": false, "uncertain": state == "uncertain", "hash": hash, "error": message }),
                );
            }

            let snapshot = cloud.fetch_offline_task_list(&ctx, &cookie, true).await?;
            let Some(task) = api::find_task_by_hash(&snapshot, &hash) else {
                op.lock().state = "uncertain".into();
                return Ok(
                    json!({"success":false,"uncertain":true,"hash":hash,"error":"115 reported a duplicate without a verifiable task. Check 115 before trying again."}),
                );
            };
            if api::remote_failed(task)
                || (api::remote_done(task)
                    && !completed_files_present(&cloud, &ctx, &cookie, task).await?)
            {
                op.lock().state = "rejected".into();
                return Ok(
                    json!({"success":false,"hash":hash,"error":"115's old download has no available files. Check the old task in 115 before saving again."}),
                );
            }
            folder_cid = task.get("wp_path_id").cloned().unwrap_or(folder_cid);
        }
        if !duplicate
            && jsv::truthy(data.get("info_hash"))
            && api::offline_task_identity(data.get("info_hash")).as_deref() != Some(hash.as_str())
        {
            op.lock().state = "uncertain".into();
            return Ok(
                json!({ "success": false, "uncertain": true, "hash": hash, "error": "115 returned a different task identity. Check Cloud before removing anything." }),
            );
        }
    }

    let task_fingerprint = if duplicate {
        None
    } else {
        cloud
            .fetch_offline_task_list(&ctx, &cookie, true)
            .await
            .ok()
            .and_then(|list| {
                api::find_task_by_hash(&list, &hash)
                    .filter(|t| jsv::string(t.get("wp_path_id")) == jsv::string(Some(&folder_cid)))
                    .and_then(api::task_fingerprint)
            })
    };
    cloud.key(&ctx, &cookie)?;
    let op_id = {
        let mut r = op.lock();
        r.state = if duplicate { "duplicate" } else { "confirmed" }.into();
        r.ownership = if duplicate { "preexisting" } else { "created" }.into();
        r.parent_cid = jsv::string_if_truthy(Some(&folder_cid));
        r.task_fingerprint = task_fingerprint;
        r.id.clone()
    };
    let name = jsv::first_truthy(&[title.as_ref(), data.get("name")])
        .cloned()
        .unwrap_or_else(|| json!("Download"));
    let now = cloud.now();
    cloud.insert_tracked_task(
        &ctx,
        &cookie,
        Tracked {
            owner,
            operation_id: op_id.clone(),
            hash: hash.clone(),
            name: name.clone(),
            percent: 0.0,
            status: "downloading".into(),
            root_name: name.clone(),
            parent_cid: folder_cid.clone(),
            added_at: now,
            ..Default::default()
        },
    )?;
    cloud.clear_task_list_cache();
    cloud.ensure_poller(&ctx);
    let subtitle_identity = subtitle_identity.await.ok().flatten();

    crate::engine::cloud_posters::remember_save(
        &cloud,
        &ctx,
        &op_id,
        &hash,
        &jsv::string(Some(&folder_cid)),
        &jsv::string(Some(&name)),
        vec![],
        subtitle_identity.as_ref(),
    )
    .await;
    let subtitle_warning = if !duplicate {
        crate::engine::subtitles::enqueue(
            &cloud,
            &ctx,
            &hash,
            &jsv::string(Some(&folder_cid)),
            &jsv::string(Some(&name)),
            vec![],
            subtitle_identity.as_ref(),
            Some(&op_id),
        )
        .await
        .err()
    } else {
        None
    };
    Ok(
        json!({ "success": true, "subtitleWarning": subtitle_warning, "duplicate": duplicate, "hash": hash, "identity": subtitle_identity, "message": if duplicate { "Already in 115 offline tasks" } else { "Saved to cloud downloads" } }),
    )
}

async fn offline_tasks(cloud: &Arc<Cloud>, ctx: &Ctx) -> Out {
    cloud.refresh_tracked_offline_tasks(ctx).await;
    let now = cloud.now();
    let current = cloud.current_session();
    let mut s = cloud.state.lock();
    s.prune_foreign_tasks(current.as_ref());
    if s.offline_tasks.is_empty() {
        return ok(json!({ "tasks": [] }));
    }
    s.expire_terminal(now);
    let mut tasks = Vec::new();
    for hash in &s.task_order {
        let Some(t) = s.offline_tasks.get(hash) else {
            continue;
        };
        if Some(&t.owner) != current.as_ref() {
            continue;
        }
        tasks.push(api::tracked_json(t));
    }
    let backoff = now < s.offline_backoff_until;
    ok(json!({ "tasks": tasks, "backoff": backoff }))
}

async fn offline_lookup(cloud: &Arc<Cloud>, ctx: &Ctx, q: &Query) -> Result<Out, CloudError> {
    let Some(hash) =
        api::normalize_offline_hash(q.get("hash").map(|h| Value::String(h.clone())).as_ref())
    else {
        return Ok(error(400, "A valid BTIH hash is required."));
    };
    let ck = cloud.read_latest(ctx).await?;
    if !ck.ok() {
        return Ok(error(401, &login_unavailable(&ck.cookies.error)));
    }
    let list = cloud
        .fetch_offline_task_list(ctx, ck.header(), true)
        .await?;
    let Some(remote) = api::find_task_by_hash(&list, &hash) else {
        return Ok(out(
            404,
            json!({ "ok": false, "error": "115 task not found." }),
        ));
    };
    let parent = jsv::digits(&jsv::string_if_truthy(remote.get("wp_path_id")));
    let root = api::root_name(remote);
    let (mut item, mut cloud_error) = (None, String::new());
    if !parent.is_empty() && !root.is_empty() {
        match cloud
            .find_item_by_name(ctx, ck.header(), &parent, &root)
            .await
        {
            Ok(found) => item = found,
            Err(e) => cloud_error = e.message,
        }
    }
    let percent = api::parse_percent(remote);
    let status_text = jsv::first_truthy(&[remote.get("status_text"), remote.get("statusText")])
        .cloned()
        .unwrap_or_else(|| json!(""));
    let task = json!({
        "name": jsv::first_truthy(&[remote.get("name")]).cloned().unwrap_or_else(|| json!("")),
        "percent": jsv::num(percent),
        "status": remote.get("status"),
        "statusText": status_text,
        "done": jsv::parse_int(remote.get("status")) == Some(2) || percent >= 100.0,
        "parentCid": parent,
        "rootName": root,
        "taskFileId": Some(api::task_file_id(remote)).filter(|v| !v.is_empty()),
        "deleteFileId": Some(api::delete_id(remote)).filter(|v| !v.is_empty()),
        "delPath": jsv::first_truthy(&[remote.get("del_path")]).cloned().unwrap_or_else(|| json!("")),
    });
    let mut task = task;
    if remote.get("status").is_none() {
        task.as_object_mut().map(|t| t.remove("status"));
    }
    Ok(ok(json!({
        "ok": true,
        "hash": hash,
        "task": task,
        "cloudReady": item.is_some(),
        "cloudMissing": item.is_none() && cloud_error.is_empty(),
        "cloudError": cloud_error,
        "cloudItem": item.map(|i| i.to_json()),
    })))
}

async fn offline_cancel(cloud: &Arc<Cloud>, ctx: &Ctx, body: &Value) -> Out {
    catch_status(
        async {
            let Some(hash) = api::normalize_offline_hash(body.get("hash")) else {
                return Ok(error(400, "A valid BTIH hash is required."));
            };
            let ck = cloud.read_latest(ctx).await?;
            if !ck.ok() {
                return Ok(error(401, "Sign in to 115 before cancelling."));
            }
            let cookie = ck.header().to_string();
            let owner = cloud.key(ctx, &cookie)?;
            let operation_id = jsv::string(body.get("operationId"));
            let (c, x, k, h, o) = (
                cloud.clone(),
                ctx.clone(),
                cookie.clone(),
                hash.clone(),
                owner.clone(),
            );
            let result = cloud
                .saves
                .rollback(&owner, &operation_id, &hash, move |op| {
                    cancel_work(c, x, k, h, o, op).boxed()
                })
                .await?;
            cloud.key(ctx, &cookie)?;
            Ok(ok(result))
        }
        .await,
    )
}

async fn cancel_work(
    cloud: Arc<Cloud>,
    ctx: Ctx,
    cookie: String,
    hash: String,
    owner: String,
    op: super::save_ops::Operation,
) -> Result<Value, CloudError> {
    let (op_id, parent_cid, fingerprint) = {
        let r = op.lock();
        (
            r.id.clone(),
            r.parent_cid.clone(),
            r.task_fingerprint.clone(),
        )
    };
    let Some(fingerprint) = fingerprint else {
        return Err(fail("This save's task identity could not be verified. Check Cloud before removing anything.", 409));
    };
    cloud.key(&ctx, &cookie)?;
    let list = cloud.fetch_offline_task_list(&ctx, &cookie, true).await?;
    cloud.key(&ctx, &cookie)?;
    let remote = api::find_task_by_hash(&list, &hash).cloned();
    let tracked_seq = {
        let s = cloud.state.lock();
        match s.offline_tasks.get(&hash) {
            Some(t) if t.owner != owner || t.operation_id != op_id => {
                return Err(fail(
                    "This task belongs to a different save. Refresh Cloud before cancelling.",
                    409,
                ))
            }
            Some(t) => Some(t.seq),
            None => None,
        }
    };
    if let Some(remote) = &remote {
        if api::task_fingerprint(remote).as_ref() != Some(&fingerprint) {
            return Err(fail("The task was replaced or changed since this save. Check Cloud before removing anything.", 409));
        }
        if jsv::truthy(remote.get("wp_path_id"))
            && jsv::string(remote.get("wp_path_id")) != parent_cid
        {
            return Err(fail(
                "The task moved since this save. Check Cloud before removing anything.",
                409,
            ));
        }
        cloud.update_tracked(remote);
    }
    if remote.is_some() && !op.lock().task_delete_started {
        let st = offline_sign(&cloud, &ctx, &cookie).await?;
        let request = Req::post(
            "https://115.com/web/lixian/?ct=lixian&ac=task_del",
            form(&[
                ("hash[0]", api::provider_task_hash(&hash)),
                ("sign", jsv::string(Some(&st.sign))),
                ("time", jsv::string(Some(&st.time))),
                ("flag", "0".into()),
            ]),
            15000,
        )
        .headers(cloud.headers(&ctx, &cookie, true)?);

        let dispatched = Arc::new(std::sync::atomic::AtomicBool::new(false));
        op.lock().task_delete_started = true;
        let sent = cloud
            .send(&ctx, request.track_dispatch(dispatched.clone()))
            .await;
        if sent.is_err() && !dispatched.load(std::sync::atomic::Ordering::SeqCst) {
            op.lock().task_delete_started = false;
        }
        let r = sent?;
        cloud.key(&ctx, &cookie)?;
        let data = r.body_or_empty();
        let detail = detail_of(&data, "unknown");
        let already_gone = ALREADY_GONE.is_match(&detail);
        if !safety::successful(&data) && !already_gone {
            if data.get("state") == Some(&Value::Bool(false)) {
                op.lock().task_delete_started = false;
            }
            return Err(fail(format!("115 rejected cancellation ({detail})."), 502));
        }
    }
    if let Some(seq) = tracked_seq {
        if let Some(t) = cloud
            .state
            .lock()
            .offline_tasks
            .get_mut(&hash)
            .filter(|t| t.seq == seq)
        {
            t.cancel_pending = true;
        }
    }

    let mut warning = String::new();
    let mut task_cancelled = false;
    let after = cloud.fetch_offline_task_list(&ctx, &cookie, true).await;
    cloud.key(&ctx, &cookie)?;
    match after {
        Ok(after) => {
            if api::find_task_by_hash(&after, &hash).is_some() && warning.is_empty() {
                warning = "115 still lists this task. Check Cloud; cancellation will not be submitted again.".into();
            } else {
                task_cancelled = true;
            }
        }
        Err(e) => {
            if warning.is_empty() {
                warning = format!("Could not confirm task removal: {}", e.message);
            }
        }
    }
    cloud.key(&ctx, &cookie)?;
    if task_cancelled {
        cloud.state.lock().remove_task(&hash);
        warning = "Task stopped. Cloud files were preserved; select them in Cloud to move them to Recycle Bin.".into();
    }
    cloud.clear_task_list_cache();
    Ok(
        json!({ "success": true, "hash": hash, "deletedFile": false, "deleteRequested": remote.is_some(), "taskCancelled": task_cancelled, "cleanupPreserved": task_cancelled, "warning": warning }),
    )
}

const STALL_AFTER_MS: i64 = 5 * 60 * 1000;

fn exact_percent(task: &Value) -> f64 {
    let raw = jsv::number(task.get("percentDone"));
    if raw.is_finite() && raw > 0.0 {
        raw.min(100.0)
    } else {
        api::parse_percent(task)
    }
}

async fn offline_downloads(cloud: &Arc<Cloud>, ctx: &Ctx) -> Result<Out, CloudError> {
    let ck = cloud.read_latest(ctx).await?;
    if !ck.ok() {
        return Ok(error(401, "Sign in to 115 to see downloads."));
    }
    let cookie = ck.header().to_string();
    let list = cloud.fetch_offline_task_list(ctx, &cookie, false).await?;
    cloud.key(ctx, &cookie)?;
    let now = cloud.now();
    let mut s = cloud.state.lock();
    let mut seen = std::collections::HashMap::new();
    let mut tasks = Vec::new();
    for t in list.iter() {
        let hash = api::task_hash(t);
        if hash.is_empty() || seen.contains_key(&hash) {
            continue;
        }
        let percent = exact_percent(t);
        let seconds = |key: &str| {
            Some(jsv::number(t.get(key)))
                .filter(|v| *v > 1e9)
                .map(|v| (v * 1000.0) as i64)
        };
        let added_at = seconds("add_time");

        let changed_at = match s.progress_seen.get(&hash) {
            Some(&(before, at)) if before == percent => at,
            Some(_) => now,
            None => seconds("last_update").max(added_at).unwrap_or(now).min(now),
        };
        seen.insert(hash.clone(), (percent, changed_at));
        let idle = now - changed_at;
        let state = if api::remote_failed(t) {
            "failed"
        } else if api::remote_done(t) {
            "done"
        } else if idle >= STALL_AFTER_MS {
            "stalled"
        } else {
            "downloading"
        };
        tasks.push(json!({
            "hash": hash,
            "name": api::root_name(t),
            "percent": percent,
            "size": jsv::number(t.get("size")).max(0.0),
            "rate": jsv::number(t.get("rateDownload")).max(0.0),
            "state": state,
            "idleMs": idle.max(0),
            "addedAt": added_at,

            "fileId": Some(api::task_file_id(t)).filter(|id| !id.is_empty()),
        }));
    }
    s.progress_seen = seen;
    Ok(ok(json!({ "ok": true, "tasks": tasks })))
}

async fn offline_remove(cloud: &Arc<Cloud>, ctx: &Ctx, body: &Value) -> Result<Out, CloudError> {
    let Some(hash) = api::normalize_offline_hash(body.get("hash")) else {
        return Ok(error(400, "A valid BTIH hash is required."));
    };
    let ck = cloud.read_latest(ctx).await?;
    if !ck.ok() {
        return Ok(error(401, "Sign in to 115 before removing a download."));
    }
    let cookie = ck.header().to_string();
    let forget = || {
        let mut s = cloud.state.lock();
        s.remove_task(&hash);
        s.progress_seen.remove(&hash);
    };
    let list = cloud.fetch_offline_task_list(ctx, &cookie, true).await?;
    cloud.key(ctx, &cookie)?;
    let Some(remote) = api::find_task_by_hash(&list, &hash).cloned() else {
        forget();
        return Ok(ok(
            json!({ "success": true, "hash": hash, "removed": true, "alreadyGone": true }),
        ));
    };
    if api::remote_done(&remote) && !api::remote_failed(&remote) {
        return Ok(error(
            409,
            "This download already finished. Its files are in Cloud.",
        ));
    }
    let st = offline_sign(cloud, ctx, &cookie).await?;
    let request = Req::post(
        "https://115.com/web/lixian/?ct=lixian&ac=task_del",
        form(&[
            ("hash[0]", api::provider_task_hash(&hash)),
            ("sign", jsv::string(Some(&st.sign))),
            ("time", jsv::string(Some(&st.time))),
            ("flag", "0".into()),
        ]),
        15000,
    )
    .headers(cloud.headers(ctx, &cookie, true)?);
    let r = cloud.send(ctx, request).await?;
    cloud.key(ctx, &cookie)?;
    let data = r.body_or_empty();
    let detail = detail_of(&data, "unknown");
    if !safety::successful(&data) && !ALREADY_GONE.is_match(&detail) {
        return Err(fail(
            format!("115 did not remove the download ({detail})."),
            502,
        ));
    }
    cloud.clear_task_list_cache();
    let after = cloud.fetch_offline_task_list(ctx, &cookie, true).await?;
    cloud.key(ctx, &cookie)?;
    if api::find_task_by_hash(&after, &hash).is_some() {
        return Err(fail(
            "115 still lists this download. Try again in a moment.",
            502,
        ));
    }
    forget();
    Ok(ok(
        json!({ "success": true, "hash": hash, "removed": true }),
    ))
}

async fn yun_list(cloud: &Arc<Cloud>, ctx: &Ctx, q: &Query) -> Result<Out, CloudError> {
    let ck = cloud.read_latest(ctx).await?;
    if !ck.ok() {
        return Ok(error(401, &login_unavailable(&ck.cookies.error)));
    }
    let cookie = ck.header();
    if q.get("refresh").map(String::as_str) == Some("1") {
        cloud.invalidate_downloads_folders(ctx, cookie);
    }
    let poster_cache = if let Some(engine) = cloud.engine.upgrade() {
        match crate::engine::subtitles::account(&ck) {
            Ok(owner) => {
                let cache = crate::engine::cloud_posters::cache(&engine);
                cache
                    .begin(&owner)
                    .await
                    .ok()
                    .map(|ticket| (cache, owner, ticket))
            }
            Err(_) => None,
        }
    } else {
        None
    };

    let listing = if q.get("readOnly").is_some_and(|v| v == "1") {
        cloud.list_existing_downloads(ctx, cookie).await
    } else {
        cloud
            .resolve_and_list_folder(ctx, cookie, LEGACY_YUN_DOWNLOADS_FOLDER, None, None)
            .await
    };
    let (cid, listed) = match listing {
        Ok(pair) => pair,
        Err(e) if e.rate_limited() => {
            return Ok(error(
                429,
                "115 is rate-limiting. Wait a moment and try again.",
            ))
        }
        Err(e) => return Ok(error(502, &format!("List failed: {}", e.message))),
    };
    let to_items = |list: &[Value], parent: &str, legacy: bool| -> Vec<Value> {
        list.iter()
            .filter_map(|it| {
                let is_file = jsv::truthy(it.get("fid"));
                let id = jsv::string(jsv::first_truthy(&[it.get("fid")]).or(it.get("cid")));
                let time = [it.get("te"), it.get("tp"), it.get("t")].iter().map(|v| jsv::number(*v)).find(|v| *v > 1e9).unwrap_or(0.0);
                let name = it.get("n").cloned().unwrap_or(Value::Null);
                if id.is_empty() || !jsv::truthy(Some(&name)) {
                    return None;
                }
                Some(json!({
                    "id": id,
                    "parentCid": parent,
                    "name": name,
                    "isFolder": !is_file,
                    "size": if is_file { jsv::int_or_zero(it.get("s")) } else { 0 },
                    "playLong": if is_file { jsv::int_or_zero(it.get("play_long")) } else { 0 },
                    "pickcode": if is_file { jsv::first_truthy(&[it.get("pc")]).cloned().unwrap_or(Value::Null) } else { Value::Null },

                    "time": jsv::num(time),
                    "legacy": legacy,
                }))
            })
            .collect()
    };
    let primary = to_items(&listed.items, &cid, false);
    let mut poster_scopes = if primary.len() == listed.items.len() {
        vec![(
            "primary".to_string(),
            (!cid.is_empty()).then(|| cid.clone()),
        )]
    } else {
        vec![]
    };
    let mut legacy_items = Vec::new();

    let legacy_cached = cloud
        .cached_folder_cid(ctx, cookie, LEGACY_YUN_DOWNLOADS_FOLDER)
        .is_some();
    let legacy_lookup = cloud
        .find_downloads_folder(ctx, cookie, LEGACY_YUN_DOWNLOADS_FOLDER)
        .await;
    let mut legacy_cid = legacy_lookup.as_ref().ok().and_then(|id| id.clone());
    if matches!(&legacy_lookup, Ok(None)) || legacy_cid.as_ref() == Some(&cid) {
        poster_scopes.push(("legacy".into(), None));
    }
    if let Some(legacy) = legacy_cid.clone().filter(|l| *l != cid) {
        match cloud
            .list_folder_items(ctx, cookie, &legacy, None, Some(3))
            .await
        {
            Ok(old) => {
                legacy_items = to_items(&old.items, &legacy, true);
                if legacy_items.len() == old.items.len() {
                    poster_scopes.push(("legacy".into(), Some(legacy)));
                }
            }
            Err(err) if legacy_cached && Cloud::may_be_stale_folder(&err) => {
                cloud.invalidate_folder_cid(
                    ctx,
                    cookie,
                    LEGACY_YUN_DOWNLOADS_FOLDER,
                    Some(&legacy),
                );
                match cloud
                    .find_downloads_folder(ctx, cookie, LEGACY_YUN_DOWNLOADS_FOLDER)
                    .await
                {
                    Ok(None) => {
                        legacy_cid = None;
                        poster_scopes.push(("legacy".into(), None));
                    }
                    Ok(Some(fresh)) if fresh != legacy && fresh != cid => {
                        legacy_cid = Some(fresh.clone());
                        if let Ok(old) = cloud
                            .list_folder_items(ctx, cookie, &fresh, None, Some(3))
                            .await
                        {
                            legacy_items = to_items(&old.items, &fresh, true);
                            if legacy_items.len() == old.items.len() {
                                poster_scopes.push(("legacy".into(), Some(fresh)));
                            }
                        }
                    }
                    Ok(Some(fresh)) if fresh == cid => {
                        legacy_cid = Some(fresh);
                        poster_scopes.push(("legacy".into(), None));
                    }
                    _ => {}
                }
            }
            Err(_) => {}
        }
    }
    let (primary_count, legacy_count) = (primary.len(), legacy_items.len());
    let mut items = primary;
    items.extend(legacy_items);
    cloud.key(ctx, cookie)?;
    let mut listing_store = None;
    if let Some((cache, owner, ticket)) = poster_cache {
        let complete: std::collections::HashSet<String> = poster_scopes
            .iter()
            .filter_map(|(_, parent)| parent.clone())
            .collect();
        match cache
            .reconcile(&owner, ticket, items.clone(), poster_scopes)
            .await
        {
            Err(_) => {
                crate::log::log("[Cloud posters] Could not update the local cache; existing artwork was preserved.");
            }
            Ok(false) => {}
            Ok(true) => {
                listing_store = Some((cache.clone(), owner.clone(), ticket));

                let pending = cache.pending(&owner).await.unwrap_or_default();
                let tasks = if pending.iter().any(|save| !save.hash.is_empty()) {
                    cloud.fetch_offline_task_list(ctx, cookie, false).await.ok()
                } else {
                    None
                };
                cloud.key(ctx, cookie)?;
                let rows: Vec<_> = items
                    .iter()
                    .filter(|item| {
                        item["parentCid"]
                            .as_str()
                            .is_some_and(|parent| complete.contains(parent))
                    })
                    .filter_map(|item| {
                        Some(safety::Item {
                            id: item["id"].as_str()?.to_owned(),
                            parent_cid: item["parentCid"].as_str()?.to_owned(),
                            name: item["name"].as_str()?.to_owned(),
                            is_folder: item["isFolder"].as_bool()?,
                            size: item["size"].as_f64().unwrap_or(0.0),
                        })
                    })
                    .collect();
                for save in pending {
                    let candidates: Vec<_> = rows
                        .iter()
                        .filter(|item| {
                            item.parent_cid == save.parent && !save.before_ids.contains(&item.id)
                        })
                        .cloned()
                        .collect();
                    let root = if save.hash.is_empty() {
                        api::match_item_by_name(&candidates, &save.name)
                            .ok()
                            .flatten()
                    } else {
                        tasks
                            .as_ref()
                            .and_then(|list| api::find_task_by_hash(list, &save.hash))
                            .filter(|task| {
                                api::remote_done(task)
                                    && !api::remote_failed(task)
                                    && jsv::string(task.get("wp_path_id")) == save.parent
                            })
                            .and_then(|task| {
                                let id = api::task_file_id(task);
                                if !id.is_empty() {
                                    candidates
                                        .iter()
                                        .find(|item| item.id == id)
                                        .filter(|item| {
                                            api::match_item_by_name(
                                                std::slice::from_ref(*item),
                                                &api::root_name(task),
                                            )
                                            .ok()
                                            .flatten()
                                            .is_some()
                                        })
                                        .cloned()
                                } else {
                                    api::match_item_by_name(&candidates, &api::root_name(task))
                                        .ok()
                                        .flatten()
                                }
                            })
                    };
                    if let Some(root) = root {
                        if cache
                            .bind(&owner, ticket, &save.id, &root.id, &root.name, &save.parent)
                            .await
                            .is_err()
                        {
                            crate::log::log("[Cloud posters] Could not associate the saved search with its downloaded item.");
                        }
                    }
                }
            }
        }

        if let Ok(stats) = cache.stats(&owner).await {
            for item in items.iter_mut() {
                let Some(stat) = item["id"].as_str().and_then(|id| stats.get(id)).copied() else {
                    continue;
                };
                if let Some(size) = stat.size.filter(|_| item["isFolder"] == json!(true)) {
                    item["totalSize"] = jsv::num(size);
                }
                if let Some(mbps) = stat.mbps.filter(|m| *m > 0.0) {
                    item["mbps"] = jsv::num(mbps);
                }
            }
        }
    }
    cloud.key(ctx, cookie)?;
    let listing = json!({
        "ok": true,
        "cid": cid,
        "legacyCid": if legacy_count > 0 { json!(legacy_cid) } else { Value::Null },
        "primaryCount": primary_count,
        "legacyCount": legacy_count,
        "items": items,
    });

    if let Some((cache, owner, ticket)) = listing_store {
        if cache
            .save_listing_for_ticket(
                &owner,
                ticket,
                &listing,
                chrono::Utc::now().timestamp_millis(),
            )
            .await
            .is_err()
        {
            crate::log::log("[Cloud] Could not keep this listing for the next launch.");
        }
    }
    Ok(ok(listing))
}

async fn yun_list_saved(cloud: &Arc<Cloud>, ctx: &Ctx) -> Result<Out, CloudError> {
    let ck = cloud.read_latest(ctx).await?;
    if !ck.ok() {
        return Ok(error(401, &login_unavailable(&ck.cookies.error)));
    }
    let missing = || Ok(error(404, "No saved Cloud listing."));
    let (Some(engine), Ok(owner)) = (
        cloud.engine.upgrade(),
        crate::engine::subtitles::account(&ck),
    ) else {
        return missing();
    };
    let cache = crate::engine::cloud_posters::cache(&engine);
    let Ok(Some((mut listing, at))) = cache.listing(&owner).await else {
        return missing();
    };
    if let (Ok(stats), Some(items)) = (cache.stats(&owner).await, listing["items"].as_array_mut()) {
        for item in items.iter_mut() {
            let Some(stat) = item["id"].as_str().and_then(|id| stats.get(id)).copied() else {
                continue;
            };
            if let Some(size) = stat.size.filter(|_| item["isFolder"] == json!(true)) {
                item["totalSize"] = jsv::num(size);
            }
            if let Some(mbps) = stat.mbps.filter(|m| *m > 0.0) {
                item["mbps"] = jsv::num(mbps);
            }
        }
    }
    listing["saved"] = json!(true);
    listing["savedAt"] = json!(at);
    Ok(ok(listing))
}

fn parse_cid(value: Option<&String>) -> Option<String> {
    let s = value.map(|v| v.trim()).unwrap_or("");
    (!s.is_empty() && s.len() <= 19 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.to_string())
}

const FOLDER_BITRATE_DEADLINE: Duration = Duration::from_secs(20);

fn stat_store(
    cloud: &Arc<Cloud>,
    ck: &super::session::Auth,
) -> Option<(crate::engine::cloud_posters::Cache, String)> {
    let engine = cloud.engine.upgrade()?;
    let owner = crate::engine::subtitles::account(ck).ok()?;
    Some((crate::engine::cloud_posters::cache(&engine), owner))
}
async fn keep_stat(
    store: Option<(crate::engine::cloud_posters::Cache, String)>,
    item: &str,
    stat: crate::engine::cloud_posters::Stat,
    value: f64,
) {
    let Some((cache, owner)) = store else { return };
    if cache.keep_stat(&owner, item, stat, value).await.is_err() {
        crate::log::log("[Cloud] Could not remember a measured size or bitrate; it will be measured again next time.");
    }
}

fn summary_bytes(summary: &Value) -> Option<f64> {
    if summary.get("state") != Some(&Value::Bool(true)) {
        return None;
    }
    let raw = summary.get("size")?;
    if let Some(n) = raw.as_f64() {
        return (n.is_finite() && n >= 0.0 && n.fract() == 0.0).then_some(n);
    }
    let text = raw.as_str()?.trim().replace(',', "");
    let caps = crate::re!(r"(?i)^([0-9]+(?:\.[0-9]+)?)\s*(B|KB|MB|GB|TB|PB)?$").captures(&text)?;
    let n: f64 = caps[1].parse().ok()?;
    let power = match caps
        .get(2)
        .map(|u| u.as_str().to_ascii_uppercase())
        .as_deref()
    {
        None | Some("B") => 0,
        Some("KB") => 1,
        Some("MB") => 2,
        Some("GB") => 3,
        Some("TB") => 4,
        _ => 5,
    };
    let bytes = (n * 1024f64.powi(power)).round();
    (bytes.is_finite() && bytes <= 9_007_199_254_740_991.0).then_some(bytes)
}

async fn folder_size(cloud: &Arc<Cloud>, ctx: &Ctx, q: &Query) -> Result<Out, CloudError> {
    let Some(cid) = parse_cid(q.get("cid")) else {
        return Ok(error(400, "cid must be a non-negative integer"));
    };
    let ck = cloud.read_latest(ctx).await?;
    if !ck.ok() {
        return Ok(error(401, "115 login unavailable."));
    }
    let store = stat_store(cloud, &ck);
    if let Some((cache, owner)) = &store {
        if let Ok(crate::engine::cloud_posters::Stats {
            size: Some(size), ..
        }) = cache.stat(owner, &cid).await
        {
            return Ok(ok(json!({"ok":true,"size":jsv::num(size)})));
        }
    }
    let cookie = ck.header();
    let request = Req::get("https://webapi.115.com/category/get", 12000)
        .query(&[("aid", "1".into()), ("cid", cid.clone())])
        .headers(cloud.headers(ctx, cookie, false)?);
    let summary = match cloud.send(ctx, request).await {
        Ok(r) => r.data,
        Err(e) if e.rate_limited() => {
            return Ok(error(429, "115 is rate-limiting. Try again shortly."))
        }
        Err(e) => {
            return Ok(error(
                502,
                &format!("Could not read the folder size: {}", e.message),
            ))
        }
    };
    cloud.key(ctx, cookie)?;
    let Some(size) = summary_bytes(&summary) else {
        return Ok(error(502, "115 did not provide a folder size."));
    };
    keep_stat(store, &cid, crate::engine::cloud_posters::Stat::Size, size).await;
    Ok(ok(json!({"ok":true,"size":jsv::num(size)})))
}

struct PendingProbe {
    size: i64,
    pickcode: String,
    fallback: bool,
    name: String,
}

async fn folder_bitrate(cloud: &Arc<Cloud>, ctx: &Ctx, q: &Query) -> Result<Out, CloudError> {
    let Some(cid) = parse_cid(q.get("cid")) else {
        return Ok(error(400, "cid must be a non-negative integer"));
    };
    let ck = cloud.read_latest(ctx).await?;
    if !ck.ok() {
        return Ok(error(401, "115 login unavailable."));
    }
    let store = stat_store(cloud, &ck);
    if let Some((cache, owner)) = &store {
        if let Ok(crate::engine::cloud_posters::Stats {
            mbps: Some(mbps), ..
        }) = cache.stat(owner, &cid).await
        {
            return Ok(ok(
                json!({ "ok": true, "mbps": jsv::num(mbps), "files": 0, "partial": false }),
            ));
        }
    }
    let cookie = ck.header();

    let deadline = tokio::time::Instant::now() + FOLDER_BITRATE_DEADLINE;
    let (mut total_bytes, mut total_secs, mut files, mut listings) = (0f64, 0f64, 0i64, 0);

    let mut partial = false;
    let mut pending: Vec<PendingProbe> = Vec::new();
    let mut queue: std::collections::VecDeque<String> =
        std::collections::VecDeque::from([cid.clone()]);
    while !queue.is_empty() && listings < 6 {
        if listings > 0 && tokio::time::Instant::now() >= deadline {
            partial = true;
            break;
        }
        let c = queue.pop_front().unwrap_or_default();
        listings += 1;
        let listed = async {
            let request = Req::get("https://webapi.115.com/files", 12000)
                .query(&[
                    ("aid", "1".into()),
                    ("cid", c.clone()),
                    ("o", "user_ptime".into()),
                    ("asc", "0".into()),
                    ("offset", "0".into()),
                    ("show_dir", "1".into()),
                    ("limit", "1000".into()),
                    ("format", "json".into()),
                ])
                .headers(cloud.headers(ctx, cookie, false)?);
            cloud.send(ctx, request).await
        }
        .await;
        let items = match listed {
            Ok(r) => r
                .data
                .get("data")
                .filter(|d| jsv::truthy(Some(d)))
                .cloned()
                .unwrap_or_else(|| json!([])),
            Err(e) if e.rate_limited() => {
                return Ok(error(429, "115 is rate-limiting. Try again shortly."))
            }
            Err(_) if listings == 1 => {
                return Ok(error(502, "Could not list this 115 folder. Try again."))
            }
            Err(_) => {
                partial = true;
                continue;
            }
        };
        let Some(items) = items.as_array() else {
            return Err(CloudError::plain("items is not iterable"));
        };
        for it in items {
            if jsv::truthy(it.get("fid")) {
                let size = jsv::int_or_zero(it.get("s"));
                if size <= 0 {
                    continue;
                }
                let pc = it.get("pc").filter(|v| jsv::truthy(Some(v)));
                let name = jsv::string_if_truthy(it.get("n"));
                if bitrate::is_cloud_video_file(it) {
                    let play = bitrate::parse_play_seconds(it.get("play_long"));
                    if play > 0.0 {
                        total_bytes += size as f64;
                        total_secs += play;
                        files += 1;
                    } else if let Some(pc) = pc {
                        pending.push(PendingProbe {
                            size,
                            pickcode: jsv::string(Some(pc)),
                            fallback: false,
                            name,
                        });
                    }
                } else if size >= 1_000_000_000 {
                    if let Some(pc) = pc {
                        pending.push(PendingProbe {
                            size,
                            pickcode: jsv::string(Some(pc)),
                            fallback: true,
                            name,
                        });
                    }
                }
            } else if jsv::truthy(it.get("cid")) && queue.len() + listings < 6 {
                let child = jsv::string(it.get("cid"));
                match bitrate::folder_enqueue_kind(&jsv::string_or_empty(it.get("n"))) {
                    FolderKind::Skip => continue,
                    FolderKind::Prefer => queue.push_front(child),
                    FolderKind::Normal => queue.push_back(child),
                }
            }
        }
        if !queue.is_empty() && cloud.setup.pacing {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    let any_real = pending.iter().any(|p| !p.fallback);
    let mut usable: Vec<&PendingProbe> = pending
        .iter()
        .filter(|p| !any_real || !p.fallback)
        .collect();
    usable.sort_by_key(|p| std::cmp::Reverse(p.size));
    let max_probes = (if usable.iter().any(|p| p.fallback) {
        2
    } else {
        6
    })
    .min(usable.len());
    for (i, it) in usable.iter().take(max_probes).enumerate() {
        let Ok(play) =
            tokio::time::timeout_at(deadline, cloud.get_play_seconds(ctx, cookie, &it.pickcode))
                .await
        else {
            partial = true;
            break;
        };
        let play = play?;
        if play > 0.0 {
            total_bytes += it.size as f64;
            total_secs += play;
            files += 1;
        }
        if i + 1 < max_probes && cloud.setup.pacing {
            tokio::time::sleep(Duration::from_millis(180)).await;
        }
    }
    if total_secs <= 0.0 {
        let mut names: Vec<String> = Vec::new();
        let mut push = |n: &str| {
            let s = n.trim().to_string();
            if !s.is_empty() && !names.contains(&s) {
                names.push(s);
            }
        };
        let mut sorted: Vec<&PendingProbe> = pending.iter().collect();
        sorted.sort_by(|a, b| {
            let ai = if bitrate::ISO_NAME.is_match(&a.name) {
                0
            } else {
                1
            };
            let bi = if bitrate::ISO_NAME.is_match(&b.name) {
                0
            } else {
                1
            };
            ai.cmp(&bi).then(b.size.cmp(&a.size))
        });
        for p in sorted {
            push(&p.name);
        }
        push(&jsv::slice_utf16(
            q.get("name").map(String::as_str).unwrap_or(""),
            400,
        ));
        let mut secs = 0.0;
        for n in &names {
            let Ok(found) = tokio::time::timeout_at(deadline, cloud.tmdb_runtime_seconds(n)).await
            else {
                partial = true;
                break;
            };
            secs = found;
            if secs > 0.0 {
                break;
            }
        }
        if secs > 0.0 {
            let pool: Vec<&PendingProbe> = pending
                .iter()
                .filter(|p| bitrate::ISO_NAME.is_match(&p.name) || !p.fallback)
                .collect();
            let sized: Vec<&PendingProbe> = if pool.is_empty() {
                pending.iter().collect()
            } else {
                pool
            };
            total_bytes = sized.iter().map(|p| p.size).max().unwrap_or(0).max(0) as f64;
            total_secs = secs;
            files = if total_bytes > 0.0 { 1 } else { 0 };
        }
    }
    let mbps = bitrate::mbps_from_size_duration(total_bytes, total_secs);

    if mbps > 0.0 && !partial {
        keep_stat(store, &cid, crate::engine::cloud_posters::Stat::Mbps, mbps).await;
    }
    Ok(ok(
        json!({ "ok": true, "mbps": jsv::num(mbps), "files": files, "partial": partial }),
    ))
}

async fn file_bitrate(cloud: &Arc<Cloud>, ctx: &Ctx, q: &Query) -> Result<Out, CloudError> {
    let Some(pickcode) =
        bitrate::parse_pickcode(q.get("pickcode").map(|v| Value::String(v.clone())).as_ref())
    else {
        return Ok(error(400, "pickcode is required"));
    };
    let size_hint = q
        .get("size")
        .and_then(|v| jsv::parse_int_str(v))
        .unwrap_or(0);
    let name = jsv::slice_utf16(q.get("name").map(String::as_str).unwrap_or(""), 400);
    let ck = cloud.read_latest(ctx).await?;
    if !ck.ok() {
        return Ok(error(401, "115 login unavailable."));
    }

    let id = parse_cid(q.get("id"));
    let store = id.as_ref().and_then(|_| stat_store(cloud, &ck));
    if let (Some((cache, owner)), Some(id)) = (&store, &id) {
        if let Ok(crate::engine::cloud_posters::Stats {
            mbps: Some(mbps), ..
        }) = cache.stat(owner, id).await
        {
            return Ok(ok(
                json!({ "ok": true, "mbps": jsv::num(mbps), "size": size_hint }),
            ));
        }
    }
    let meta = match cloud.get_video_meta(ctx, ck.header(), &pickcode).await {
        Ok(m) => m,
        Err(e) if e.rate_limited() => {
            return Ok(error(429, "115 is rate-limiting - try again shortly."))
        }
        Err(e) => return Ok(error(502, &format!("Video lookup failed: {}", e.message))),
    };
    let size = if size_hint != 0 { size_hint } else { meta.size };
    let mut play = meta.play_long;
    if play == 0.0 && bitrate::iso_runtime_lookup_allowed(&name) {
        play = cloud.tmdb_runtime_seconds(&name).await;
    }
    let mbps = bitrate::mbps_from_size_duration(size as f64, play);
    if let (Some(id), true) = (&id, mbps > 0.0) {
        keep_stat(store, id, crate::engine::cloud_posters::Stat::Mbps, mbps).await;
    }
    Ok(ok(
        json!({ "ok": true, "mbps": jsv::num(mbps), "playLong": jsv::num(play), "size": size }),
    ))
}

async fn delete(cloud: &Arc<Cloud>, ctx: &Ctx, body: &Value) -> Result<Out, CloudError> {
    let id = body.get("id");
    if !jsv::truthy(id) {
        return Ok(error(400, "id is required."));
    }
    let ck = cloud.read_latest(ctx).await?;
    if !ck.ok() {
        return Ok(error(401, &login_unavailable(&ck.cookies.error)));
    }
    let pid = safety::id(body.get("parentCid"), false)?;
    safety::id(id, false)?;
    let mut recycled_hashes = cloud
        .fetch_offline_task_list(ctx, ck.header(), false)
        .await
        .ok()
        .map(|tasks| {
            tasks
                .iter()
                .filter(|task| {
                    jsv::string(task.get("wp_path_id")) == pid
                        && api::task_file_id(task) == jsv::string(id)
                })
                .map(api::task_hash)
                .filter(|hash| !hash.is_empty())
                .collect::<Vec<_>>()
        });
    if let (Some(engine), Some(hashes)) = (cloud.engine.upgrade(), recycled_hashes.as_mut()) {
        match crate::engine::subtitles::recycled_download_hashes(
            &engine,
            ctx,
            &pid,
            &jsv::string(id),
        )
        .await
        {
            Ok(organized) => {
                for hash in organized {
                    if !hashes.contains(&hash) {
                        hashes.push(hash);
                    }
                }
            }
            Err(_) => recycled_hashes = None,
        }
    }
    let d = match cloud
        .move_to_recycle(
            ctx,
            ck.header(),
            &[id.cloned().unwrap_or(Value::Null)],
            &json!(pid),
        )
        .await
    {
        Ok(d) => d,
        Err(e) if e.rate_limited() => {
            return Ok(error(
                429,
                "115 is rate-limiting. Wait a moment and try again.",
            ))
        }
        Err(e) => return Ok(error(502, &format!("Delete request failed: {}", e.message))),
    };
    if safety::recycle_accepted(&d) {
        return Ok(ok(
            json!({ "success": true, "message": "Moved to 115 Recycle Bin", "recycledHashes":recycled_hashes }),
        ));
    }
    Ok(error(
        500,
        &format!(
            "115 rejected the delete ({}).",
            safety::rejection_detail(&d)
        ),
    ))
}
