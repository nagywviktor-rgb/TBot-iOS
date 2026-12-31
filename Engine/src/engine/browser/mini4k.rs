use crate::engine::{credentials, Shared};
use crate::paths::write_replacing;
use parking_lot::Mutex;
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
) -> Result<(), String> {
    if let Some(ua) = user_agent.map(str::trim).filter(|s| !s.is_empty()) {
        write_replacing(&ua_file(engine), ua)
            .map_err(|_| "Could not save the Mini4K browser identity.")?;
        *state(engine).user_agent.lock() = Some(ua.to_string());
    }
    if let Some(header) = cookies.filter(|s| !s.is_empty()) {
        write_replacing(&cookie_file(engine), header)
            .map_err(|_| "Could not save the Mini4K session.")?;
    }
    Ok(())
}

pub fn clear_login_files(engine: &Shared) -> Result<(), String> {
    *state(engine).user_agent.lock() = None;
    clear_rejected_login();
    let mut failed = false;
    for path in [cookie_file(engine), ua_file(engine)] {
        if let Err(e) = std::fs::remove_file(path) {
            failed |= e.kind() != std::io::ErrorKind::NotFound;
        }
    }
    if failed {
        return Err("Could not clear the Mini4K session files. Try Clear Account again.".into());
    }
    Ok(())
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
