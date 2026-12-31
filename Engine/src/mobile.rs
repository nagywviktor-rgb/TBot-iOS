use crate::{
    engine::{self, Dispatcher, Shared},
    paths::Paths,
};
use serde_json::{json, Value};
use std::{
    ffi::{c_char, CStr, CString},
    sync::OnceLock,
    time::Duration,
};
use tokio::runtime::Runtime;

pub struct Instance {
    runtime: Runtime,
    state: Shared,
    api: Dispatcher,
}
static APP: OnceLock<Instance> = OnceLock::new();

impl Instance {
    pub fn start(root: &str) -> Result<Self, String> {
        let paths = Paths::new(root.into());
        std::fs::create_dir_all(&paths.engine).map_err(|_| "Storage unavailable")?;
        paths.ensure();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_stack_size(4 * 1024 * 1024)
            .enable_all()
            .build()
            .map_err(|_| "Runtime failed")?;
        let (state, api) = runtime.block_on(async {
            let state = engine::Engine::new(paths);
            state.db.open_in_background();
            state.start();
            tokio::time::timeout(Duration::from_secs(20), state.net.ready())
                .await
                .map_err(|_| "Startup timed out")??;
            let api = Dispatcher::new(state.clone());
            Ok::<_, String>((state, api))
        })?;
        Ok(Instance {
            runtime,
            state,
            api,
        })
    }

    pub fn request(&self, path: &str, body: &str) -> Result<Value, String> {
        request_with(self, path, body).map_err(|e| e.message)
    }
}

pub fn start(root: &str) -> Result<(), String> {
    if APP.get().is_some() {
        return Ok(());
    }
    let instance = Instance::start(root)?;
    APP.set(instance).map_err(|_| "Already running".to_owned())
}

pub fn wait_web_job() -> String {
    let revision = crate::web::revision();
    if let Some(job) = crate::web::next() {
        return job;
    }
    crate::web::wait(revision, 5000);
    crate::web::next().unwrap_or_default()
}

// The iPhone UI confirms one item in the current listing. Never accept a
// missing session (the underlying routes also support older desktop clients).
fn confirmed_item(body: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    value["confirmed"] == true
        && ["cloudSession", "id", "parentCid"].iter().all(|key| {
            value[*key]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s != "0")
        })
        && value["id"] != value["parentCid"]
}

pub fn request(path: &str, body: &str) -> Result<Value, String> {
    let m = APP.get().ok_or("Library unavailable")?;
    request_with(m, path, body).map_err(|e| e.message)
}

#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BridgeFailure {
    #[serde(rename = "error")]
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
}
impl From<String> for BridgeFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            ..Self::default()
        }
    }
}
impl From<&str> for BridgeFailure {
    fn from(message: &str) -> Self {
        Self::from(message.to_owned())
    }
}

fn call_for_ui(path: &str, body: &str) -> Result<Value, BridgeFailure> {
    request_with(APP.get().ok_or("Library unavailable")?, path, body)
}

fn request_with(m: &Instance, path: &str, body: &str) -> Result<Value, BridgeFailure> {
    if path == "/mobile/diagnostics" {
        let change = if body.is_empty() {
            None
        } else {
            Some(serde_json::from_str(body).map_err(|_| "Invalid diagnostics setting")?)
        };
        return m
            .state
            .diagnostics
            .settings(change.as_ref())
            .map_err(Into::into);
    }
    if path == "/mobile/sources" {
        return Ok(json!({"sources": engine::native_shared::catalogue::LIVE}));
    }
    if path == "/mobile/mini4k/clear" && body == "{}" {
        m.runtime.block_on(async {
            engine::search::sources::mini4k::clear_session(&m.state)?;
            engine::credentials::save(&m.state, "mini4k", &json!({}))
                .await
                .map_err(|(_, e)| e)?;
            Ok::<_, String>(())
        })?;
        return Ok(json!({"ok":true}));
    }
    if path == "/mobile/mini4k/renew" {
        let value: Value = serde_json::from_str(body).map_err(|_| "Invalid renewal")?;
        engine::search::sources::mini4k::mark_renewing(
            &m.state,
            value["active"].as_bool().ok_or("Invalid renewal")?,
        );
        return Ok(json!({"ok":true}));
    }
    if path == "/mobile/mini4k" {
        let value: Value = serde_json::from_str(body).map_err(|_| "Invalid session")?;
        let cookie = value["cookie"].as_str().unwrap_or("");
        if cookie.is_empty() || cookie.contains(['\r', '\n']) {
            return Err("Sign in on Mini4K first.".into());
        }
        let _guard = m.runtime.enter();
        engine::search::sources::mini4k::apply_verified_session(
            &m.state,
            cookie.into(),
            value["agent"].as_str().map(str::to_owned),
        )?;
        return Ok(json!({"ok":true}));
    }
    let route = path.split('?').next().unwrap_or("");
    let allowed = match route {
        "/api/discovery/feed"
        | "/api/suggestions"
        | "/api/115/poster"
        | "/api/115/poster-image" => body.is_empty(),
        "/api/115/folder-size" | "/api/guangya/folder-size" => body.is_empty(),
        "/api/115/delete" | "/api/guangya/delete" => path == route && confirmed_item(body),
        "/api/release-check/batch" => !body.is_empty(),
        rest if rest.starts_with("/api/discovery/title/") => {
            body.is_empty()
                && rest["/api/discovery/title/".len()..]
                    .split_once('/')
                    .is_some_and(|(kind, id)| {
                        matches!(kind, "movie" | "tv") && id.parse::<u32>().is_ok_and(|n| n > 0)
                    })
        }
        "/api/live-search"
        | "/api/live-search/status"
        | "/api/live-search/cancel"
        | "/api/source-credentials"
        | "/api/torrents" => true,
        rest if rest.starts_with("/api/torrents/") => rest.ends_with("/resolve-magnet"),
        rest => matches!(
            rest.strip_prefix("/api/115/")
                .or_else(|| rest.strip_prefix("/api/guangya/")),
            Some(
                "auth-status"
                    | "qr/token"
                    | "qr/status"
                    | "yun-list"
                    | "offline-add"
                    | "storage"
                    | "offline-downloads"
                    | "offline-tasks"
            )
        ),
    };
    if !allowed {
        return Err("Unknown operation".into());
    }
    let (verb, content) = if body.is_empty() {
        (http::Method::GET, None)
    } else {
        (http::Method::POST, Some(body.as_bytes().to_vec()))
    };
    let r = m.runtime.block_on(m.api.dispatch(
        verb,
        path,
        content,
        "application/json",
        Duration::from_secs(210),
    ))?;
    decode_response(route, r)
}

fn decode_response(route: &str, r: engine::ApiResponse) -> Result<Value, BridgeFailure> {
    // The bridge accepts JSON. Only the local Cloud artwork route returns image bytes.
    if route == "/api/115/poster-image" && r.status == 200 {
        use base64::Engine;
        return Ok(json!({"image":base64::engine::general_purpose::STANDARD.encode(&r.body)}));
    }
    let decoded = serde_json::from_slice::<Value>(&r.body);
    if r.status >= 400 || decoded.as_ref().is_ok_and(|v| v["ok"] == false) {
        let v = decoded.unwrap_or(Value::Null);
        let message = v["error"]
            .as_str()
            .or_else(|| v["message"].as_str())
            .filter(|m| !m.trim().is_empty())
            .unwrap_or("Request failed")
            .chars()
            .take(220)
            .collect();
        return Err(BridgeFailure {
            message,
            status: Some(r.status),
            retry_after: r.retry_after,
            session: v["session"].as_str().map(str::to_owned),
        });
    }
    let v = decoded.map_err(|_| "Unreadable response")?;
    Ok(v)
}

fn output(s: String) -> *mut c_char {
    CString::new(s).map_or(std::ptr::null_mut(), CString::into_raw)
}
unsafe fn read(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    CStr::from_ptr(p).to_string_lossy().into_owned()
}
/// # Safety
/// Non-null string arguments must be readable, NUL-terminated and valid
/// for the duration of the call. Release returned strings with `tbot_free`.
#[no_mangle]
pub unsafe extern "C" fn tbot_start(root: *const c_char) -> bool {
    std::panic::catch_unwind(|| start(&read(root)).is_ok()).unwrap_or(false)
}
/// # Safety
/// Non-null string arguments must be readable, NUL-terminated and valid
/// for the duration of the call. Release returned strings with `tbot_free`.
#[no_mangle]
pub unsafe extern "C" fn tbot_call(path: *const c_char, body: *const c_char) -> *mut c_char {
    output(
        std::panic::catch_unwind(|| match call_for_ui(&read(path), &read(body)) {
            Ok(v) => json!({"value":v}),
            Err(e) => json!(e),
        })
        .unwrap_or_else(|_| json!({"error":"Operation interrupted"}))
        .to_string(),
    )
}
/// # Safety
/// Non-null string arguments must be readable, NUL-terminated and valid
/// for the duration of the call. Release returned strings with `tbot_free`.
#[no_mangle]
pub unsafe extern "C" fn tbot_web_use_session(source: *const c_char) {
    crate::web::use_session(&read(source));
}
#[no_mangle]
pub extern "C" fn tbot_web_revision() -> u64 {
    crate::web::revision()
}
#[no_mangle]
pub extern "C" fn tbot_web_wait(revision: u64) {
    crate::web::wait(revision, 5000)
}
#[no_mangle]
pub extern "C" fn tbot_web_wake() {
    crate::web::wake()
}
#[no_mangle]
pub extern "C" fn tbot_web_active(id: u64) -> bool {
    crate::web::active(id)
}
#[no_mangle]
pub extern "C" fn tbot_web_verifying(id: u64, active: bool) {
    crate::web::verifying(id, active)
}
/// # Safety
/// Non-null string arguments must be readable, NUL-terminated and valid
/// for the duration of the call. Release returned strings with `tbot_free`.
#[no_mangle]
pub unsafe extern "C" fn tbot_web_fail_retry(id: u64, code: i32, header: *const c_char) {
    crate::web::fail_with_retry(id, code, Some(read(header)))
}
#[no_mangle]
pub extern "C" fn tbot_web_next() -> *mut c_char {
    crate::web::next().map_or(std::ptr::null_mut(), output)
}
/// # Safety
/// Non-null string arguments must be readable, NUL-terminated and valid
/// for the duration of the call. Release returned strings with `tbot_free`.
#[no_mangle]
pub unsafe extern "C" fn tbot_web_finish(id: u64, s: *const c_char) {
    crate::web::finish(id, read(s))
}
#[no_mangle]
pub extern "C" fn tbot_web_fail(id: u64, code: i32) {
    crate::web::fail(id, code)
}
/// # Safety
/// Pass null or an unchanged, previously unreleased string from this bridge.
#[no_mangle]
pub unsafe extern "C" fn tbot_free(p: *mut c_char) {
    if !p.is_null() {
        drop(CString::from_raw(p));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ui_retains_only_status_retry_and_session_for_errors() {
        for (status, body) in [
            (
                429,
                br#"{"error":"Slow down","session":"fixture","auth":"private"}"#.as_slice(),
            ),
            (503, b"not json".as_slice()),
        ] {
            let error = decode_response(
                "/api/115/yun-list",
                engine::ApiResponse {
                    status,
                    retry_after: Some("120".into()),
                    body: body.to_vec().into(),
                },
            )
            .unwrap_err();
            let envelope = json!(error);
            assert_eq!(envelope["status"], status);
            assert_eq!(envelope["retryAfter"], "120");
            if status == 429 {
                assert_eq!(envelope["session"], "fixture");
            }
            assert!(envelope.get("auth").is_none());
        }
    }
}
