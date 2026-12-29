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
        request_with(self, path, body)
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
    crate::web::next_blocking()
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
    request_with(m, path, body)
}

fn request_with(m: &Instance, path: &str, body: &str) -> Result<Value, String> {
    if path == "/mobile/sources" {
        return Ok(json!({"sources": engine::native_shared::catalogue::LIVE}));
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
        );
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
    // The bridge accepts JSON. Only the local Cloud artwork route returns image bytes.
    if route == "/api/115/poster-image" && r.status == 200 {
        use base64::Engine;
        return Ok(json!({"image":base64::engine::general_purpose::STANDARD.encode(&r.body)}));
    }
    let v: Value = serde_json::from_slice(&r.body).map_err(|_| "Unreadable response")?;
    if r.status >= 400 || v["ok"] == false {
        return Err(v["error"]
            .as_str()
            .or_else(|| v["message"].as_str())
            .unwrap_or("Request failed")
            .chars()
            .take(220)
            .collect());
    }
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
#[no_mangle]
pub unsafe extern "C" fn tbot_start(root: *const c_char) -> bool {
    std::panic::catch_unwind(|| start(&read(root)).is_ok()).unwrap_or(false)
}
#[no_mangle]
pub unsafe extern "C" fn tbot_call(path: *const c_char, body: *const c_char) -> *mut c_char {
    output(
        std::panic::catch_unwind(|| match request(&read(path), &read(body)) {
            Ok(v) => json!({"value":v}),
            Err(e) => json!({"error":e}),
        })
        .unwrap_or_else(|_| json!({"error":"Operation interrupted"}))
        .to_string(),
    )
}
#[no_mangle]
pub unsafe extern "C" fn tbot_web_use_session(source: *const c_char) {
    crate::web::use_session(&read(source));
}
#[no_mangle]
pub extern "C" fn tbot_web_next() -> *mut c_char {
    crate::web::next().map_or(std::ptr::null_mut(), output)
}
#[no_mangle]
pub unsafe extern "C" fn tbot_web_finish(id: u64, s: *const c_char) {
    crate::web::finish(id, read(s))
}
#[no_mangle]
pub extern "C" fn tbot_web_fail(id: u64, code: i32) {
    crate::web::fail(id, code)
}
#[no_mangle]
pub unsafe extern "C" fn tbot_free(p: *mut c_char) {
    if !p.is_null() {
        drop(CString::from_raw(p));
    }
}
