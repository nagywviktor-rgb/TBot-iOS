use crate::engine::{credentials, Shared};
use crate::paths::write_replacing;
use parking_lot::Mutex;
use serde_json::Value;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Mini4kState {
    user_agent: Mutex<Option<String>>,
}

fn state(engine: &Shared) -> std::sync::Arc<Mini4kState> {
    engine.ext(Mini4kState::default)
}

pub fn cookie_file(engine: &Shared) -> PathBuf {
    match engine.config.raw("MINI4K_COOKIE_FILE") {
        Some(path) if !path.trim().is_empty() => PathBuf::from(path),
        _ => engine.paths.engine.join(".mini4k-cookie.txt"),
    }
}

pub fn ua_file(engine: &Shared) -> PathBuf {
    engine.paths.engine.join(".mini4k-ua.txt")
}

pub fn normalize_cookie_header(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let pairs = |value: &Value| -> Option<String> {
        match value {
            Value::Array(list) => Some(
                list.iter()
                    .filter(|c| {
                        c.get("name")
                            .and_then(Value::as_str)
                            .is_some_and(|n| !n.is_empty())
                            && c.get("value").is_some()
                    })
                    .map(|c| {
                        format!(
                            "{}={}",
                            c["name"].as_str().unwrap_or(""),
                            js_string(&c["value"])
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; "),
            ),
            Value::Object(map) => Some(
                map.iter()
                    .filter(|(k, _)| !k.is_empty())
                    .map(|(k, v)| format!("{k}={}", js_string(v)))
                    .collect::<Vec<_>>()
                    .join("; "),
            ),
            _ => None,
        }
    };
    if let Ok(parsed) = serde_json::from_str::<Value>(text) {
        if let Some(header) = pairs(&parsed) {
            return header;
        }
    }
    let attribute =
        regex::Regex::new(r"(?i)^(path|domain|expires|max-age|secure|httponly|samesite)$").unwrap();
    regex::Regex::new(r";\s*")
        .unwrap()
        .split(text)
        .map(str::trim)
        .filter(|part| {
            !part.is_empty()
                && part.contains('=')
                && !attribute.is_match(part.split('=').next().unwrap_or(""))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn js_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

pub fn manual_cookie_header(engine: &Shared) -> Result<(String, String), String> {
    pick_manual_cookie(
        engine.config.raw("MINI4K_COOKIE"),
        engine.config.raw("MINI4K_COOKIE_HEADER"),
        || {
            let file = cookie_file(engine);
            let text = std::fs::read_to_string(&file).ok()?;
            Some((
                text,
                file.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ))
        },
    )
}

fn pick_manual_cookie(
    env: Option<String>,
    header: Option<String>,
    file: impl FnOnce() -> Option<(String, String)>,
) -> Result<(String, String), String> {
    let env = env
        .filter(|value| !value.is_empty())
        .or(header)
        .unwrap_or_default();
    let env_cookie = normalize_cookie_header(&env);
    if !env_cookie.is_empty() {
        return Ok((env_cookie, "MINI4K_COOKIE".into()));
    }
    if let Some((text, name)) = file() {
        let cookie = normalize_cookie_header(&text);
        if !cookie.is_empty() {
            return Ok((cookie, name));
        }
    }
    Err("no Mini4k cookie env/file configured".into())
}

#[derive(Debug, PartialEq)]
enum LoginStart {
    Stored(String, String),
    Public,
    Browser,
}

fn login_start(
    force_browser_login: bool,
    needs_cookie_login: bool,
    stored: impl FnOnce() -> Result<(String, String), String>,
) -> LoginStart {
    if force_browser_login || needs_cookie_login {
        return LoginStart::Browser;
    }
    match stored() {
        Ok((cookie, source)) => LoginStart::Stored(cookie, source),
        Err(_) => LoginStart::Public,
    }
}

static REJECTED_LOGIN: Mutex<Option<(u64, Instant)>> = Mutex::new(None);
const REJECTED_LOGIN_PAUSE: Duration = Duration::from_secs(30 * 60);

fn login_key(username: &str, password: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (username, password).hash(&mut hasher);
    hasher.finish()
}

fn may_submit_login(rejected: Option<(u64, Instant)>, key: u64, now: Instant) -> bool {
    !matches!(rejected, Some((k, at)) if k == key && now.duration_since(at) < REJECTED_LOGIN_PAUSE)
}

pub(crate) fn clear_rejected_login() {
    *REJECTED_LOGIN.lock() = None;
}

pub fn saved_login_usable(engine: &Shared) -> bool {
    let username = credentials::value(engine, "mini4k", "username")
        .trim()
        .to_string();
    let password = credentials::value(engine, "mini4k", "password");
    !username.is_empty()
        && !password.is_empty()
        && may_submit_login(
            *REJECTED_LOGIN.lock(),
            login_key(&username, &password),
            Instant::now(),
        )
}

pub struct BrowserLogin {
    pub cookies: String,
    pub user_agent: Option<String>,
    pub persist_cookies: bool,
}

pub fn save_login_files(
    engine: &Shared,
    cookies: Option<&str>,
    user_agent: Option<&str>,
    log_line: &(dyn Fn(&str) + Send + Sync),
) {
    if let Some(ua) = user_agent.map(str::trim).filter(|s| !s.is_empty()) {
        let st = state(engine);
        if st.user_agent.lock().as_deref() != Some(ua) {
            *st.user_agent.lock() = Some(ua.to_string());
            let _ = write_replacing(&ua_file(engine), ua);
        }
    }
    if let Some(header) = cookies.filter(|s| !s.is_empty()) {
        let file = cookie_file(engine);
        match write_replacing(&file, header) {
            Ok(()) => log_line(&format!(
                "Mini4k: Saved browser cookies to {}",
                file.display()
            )),
            Err(e) => log_line(&format!("Mini4k: Failed to save cookies to file: {e}")),
        }
    }
}

pub(crate) const SIGN_IN_BLOCKED: &str =
    "Mini4K requires browser verification. Sign-in is paused for 10 minutes.";

pub async fn login_mini4k(
    _: &Shared,
    _: bool,
    _: bool,
    _: &(dyn Fn(&str) + Send + Sync),
) -> Result<BrowserLogin, String> {
    Err("Sign in to Mini4K in Settings, then search again.".into())
}
