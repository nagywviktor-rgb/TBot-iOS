use super::{capture_owner, changed, ensure_owner, state, RequestOwner, State, NOT_CONFIGURED};
use crate::engine::search::http::{send_with, Req, Resp};
use crate::engine::search::task::{delay, guarded, throw_if_cancelled, CrawlError, CrawlResult};
use crate::engine::search::util::{js_string, truthy};
use crate::engine::Shared;
use crate::log::log as console_log;
use serde_json::{json, Value};

#[derive(Clone)]
pub(super) struct AuthError {
    message: String,
    transport: Option<bool>,
}

pub fn is_transport_failure(err: &CrawlError) -> bool {
    let code = err.code.as_deref().unwrap_or("");

    if [
        "TBOT_CANCELLED",
        "TBOT_CRAWL_DEADLINE",
        "ABORT_ERR",
        "ERR_CANCELED",
        "ALIST_AUTH_FAILED",
        "ALIST_CREDENTIALS_CHANGED",
        "ERR_INVALID_URL",
    ]
    .contains(&code)
    {
        return false;
    }
    if [
        "ECONNRESET",
        "ECONNREFUSED",
        "ETIMEDOUT",
        "ENOTFOUND",
        "EHOSTUNREACH",
        "ECONNABORTED",
        "EPROTO",
        "ALIST_LOGIN_FAILED",
    ]
    .contains(&code)
    {
        return true;
    }
    if !err.has_response {
        return true;
    }
    let looks_like_alist_api = err
        .data
        .as_deref()
        .and_then(Value::as_object)
        .is_some_and(|d| d.contains_key("code"));
    if !looks_like_alist_api {
        return true;
    }
    err.status_or_zero() >= 500
}

pub fn describe_auth_failure(message: Option<&str>, transport: bool) -> String {
    match message {
        None => "AList authentication failed".into(),
        Some(message) if transport => format!(
            "AList authentication failed -- but this looks like a network/proxy block on the direct route, not a login rejection: {message}. AList is direct-only; do not enable a VPN proxy for this source."
        ),
        Some(message) => format!("AList authentication failed: {message}"),
    }
}

fn describe_last(state: &State) -> String {
    match state.last_auth_error.lock().clone() {
        None => describe_auth_failure(None, false),
        Some(e) => describe_auth_failure(Some(&e.message), e.transport.unwrap_or(false)),
    }
}

fn allowed_api_target(host: &str, target: &url::Url) -> bool {
    if !crate::engine::credentials::valid_alist_server(host) {
        return false;
    }
    let base = host.trim_end_matches('/');
    ["/api/auth/login", "/api/fs/search", "/api/fs/get"]
        .iter()
        .any(|path| url::Url::parse(&format!("{base}{path}")).as_ref() == Ok(target))
}

pub(super) async fn alist_send(engine: &Shared, mut req: Req) -> CrawlResult<Resp> {
    throw_if_cancelled()?;
    req.max_bytes = Some(if req.method == reqwest::Method::POST {
        4 * 1024 * 1024
    } else {
        crate::engine::search::crawl_utils::MAX_METADATA_BYTES
    });
    let full = req.full_url();
    let url = url::Url::parse(&full)
        .map_err(|_| CrawlError::new("Invalid AList address").code("ERR_INVALID_URL"))?;
    guarded(None, async {
        let route = crate::engine::net::Route::Lan;
        let client = if req.method == reqwest::Method::POST {
            if !allowed_api_target(&super::host(engine), &url) {
                return Err(CrawlError::new("Invalid AList address.").code("ERR_INVALID_URL"));
            }
            engine
                .net
                .source_client_no_redirects(&url, "AList", Some(route), false)
                .await
        } else {
            engine.net.client_via(route, &url).await
        }
        .map_err(CrawlError::new)?;
        send_with(&client, req, url, None).await
    })
    .await
}

async fn get_token(engine: &Shared, state: &State, owner: &RequestOwner) -> Option<String> {
    let rev = owner.revision;

    if !owner.account.configured() {
        *state.last_auth_error.lock() = Some(AuthError {
            message: NOT_CONFIGURED.into(),
            transport: None,
        });
        return None;
    }

    let seen = state.logins.lock().0;
    if let Some(token) = cached_token(state, rev) {
        return Some(token);
    }
    let _login = guarded(None, async { Ok(state.login_lock.lock().await) })
        .await
        .ok()?;
    if ensure_owner(engine, state, owner).is_err() {
        return None;
    }
    let (finished, finished_rev) = *state.logins.lock();
    if finished != seen && finished_rev == rev {
        return cached_token(state, rev);
    }
    let body = json!({
        "username": owner.account.username,
        "password": owner.account.password,
    });
    let response = alist_send(
        engine,
        Req::post_json(format!("{}/api/auth/login", owner.account.host), body).timeout(30_000),
    )
    .await;

    if ensure_owner(engine, state, owner).is_err() {
        return None;
    }
    match response {
        Ok(response) => {
            let data = response.data();
            let token = data
                .get("data")
                .and_then(|d| d.get("token"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned);
            if super::status_code(&data) == Some(200) {
                if let Some(token) = token {
                    *state.token.lock() = Some((rev, token.clone()));
                    *state.last_auth_error.lock() = None;
                    finish_login(state, rev);
                    return Some(token);
                }
            }

            let reason = match data.get("message").filter(|m| truthy(m)) {
                Some(m) => js_string(Some(m)),
                None => format!(
                    "unexpected response code {}",
                    data.get("code")
                        .map(|c| js_string(Some(c)))
                        .unwrap_or_else(|| "undefined".into())
                ),
            };
            *state.last_auth_error.lock() = Some(AuthError {
                message: format!("AList login rejected: {reason}"),
                transport: Some(false),
            });
        }
        Err(err) => {
            if throw_if_cancelled().is_err() {
                return None;
            }
            *state.last_auth_error.lock() = Some(AuthError {
                message: err.message.clone(),
                transport: Some(is_transport_failure(&err)),
            });
            console_log(format!("[AList Auth] Login failed: {}", err.message));
        }
    }
    finish_login(state, rev);
    None
}

fn cached_token(state: &State, rev: u64) -> Option<String> {
    state
        .token
        .lock()
        .clone()
        .filter(|(token_rev, _)| *token_rev == rev)
        .map(|(_, token)| token)
}

fn finish_login(state: &State, rev: u64) {
    let mut logins = state.logins.lock();
    *logins = (logins.0 + 1, rev);
}

fn forget_token(state: &State, refused_revision: u64, refused: &str) {
    let mut token = state.token.lock();
    if token
        .as_ref()
        .is_some_and(|(revision, current)| *revision == refused_revision && current == refused)
    {
        *token = None;
    }
}

fn authed_post(url: &str, body: &Value, token: &str, timeout: u64) -> Req {
    Req::post_json(url, body.clone())
        .header("Content-Type", "application/json")
        .header("Authorization", token)
        .timeout(timeout)
}

fn login_failure(state: &State) -> CrawlError {
    let rejected = state
        .last_auth_error
        .lock()
        .as_ref()
        .is_some_and(|e| e.transport != Some(true));
    CrawlError::new(describe_last(state)).code(if rejected {
        "ALIST_AUTH_FAILED"
    } else {
        "ALIST_LOGIN_FAILED"
    })
}

async fn token_for(engine: &Shared, state: &State, owner: &RequestOwner) -> CrawlResult<String> {
    ensure_owner(engine, state, owner)?;
    let token = get_token(engine, state, owner).await;
    throw_if_cancelled()?;
    ensure_owner(engine, state, owner)?;
    token.ok_or_else(|| login_failure(state))
}

fn refused(result: &CrawlResult<Resp>) -> bool {
    match result {
        Ok(response) => matches!(super::status_code(&response.data()), Some(401 | 403)),
        Err(err) => matches!(err.status, Some(401 | 403)),
    }
}

async fn request_once(
    engine: &Shared,
    state: &State,
    owner: &RequestOwner,
    url: &str,
    body: &Value,
    timeout: u64,
) -> CrawlResult<Resp> {
    throw_if_cancelled()?;
    let token = token_for(engine, state, owner).await?;
    let first = alist_send(engine, authed_post(url, body, &token, timeout)).await;
    throw_if_cancelled()?;
    ensure_owner(engine, state, owner)?;
    if !refused(&first) {
        return first;
    }
    if let Err(err) = &first {
        console_log(format!(
            "[AList Request] Request returned status {}. Resetting token and retrying...",
            err.status_or_zero()
        ));
    }
    forget_token(state, owner.revision, &token);
    let token = token_for(engine, state, owner).await?;
    let response = alist_send(engine, authed_post(url, body, &token, timeout)).await;
    throw_if_cancelled()?;
    ensure_owner(engine, state, owner)?;
    response
}

pub(super) async fn alist_request(
    engine: &Shared,
    url: &str,
    body: Value,
    timeout: u64,
) -> CrawlResult<Resp> {
    const MAX_RETRIES: u32 = 2;
    let state = state(engine);
    let owner = capture_owner(engine, &state);

    super::check_scope(&owner.account.scope)?;
    if !url.starts_with(&format!("{}/", owner.account.host)) {
        return Err(changed());
    }
    let mut attempt = 0;
    loop {
        throw_if_cancelled()?;
        ensure_owner(engine, &state, &owner)?;
        match request_once(engine, &state, &owner, url, &body, timeout).await {
            Ok(response) => return Ok(response),
            Err(err) => {
                throw_if_cancelled()?;
                ensure_owner(engine, &state, &owner)?;
                if attempt < MAX_RETRIES && is_transport_failure(&err) {
                    let backoff = 400 * 2u64.pow(attempt);
                    console_log(format!("[AList Request] Transport failure ({}); retrying in {backoff}ms (attempt {}/{MAX_RETRIES})...", err.message, attempt + 1));
                    delay(backoff).await?;
                    attempt += 1;
                    continue;
                }
                return Err(err);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::allowed_api_target;

    #[test]
    fn only_configured_alist_api_can_receive_credentials() {
        let host = "http://example.invalid:5244/base";
        let allowed = |s: &str| allowed_api_target(host, &url::Url::parse(s).unwrap());
        for path in ["auth/login", "fs/search", "fs/get"] {
            assert!(allowed(&format!("{host}/api/{path}")));
        }
        for target in [
            "http://other.invalid:5244/base/api/fs/search",
            "http://example.invalid/base/api/fs/search",
            "http://example.invalid:5244/api/fs/search",
            "http://example.invalid:5244/base/api/fs/delete",
            "http://example.invalid:5244/base/api/fs/get?x=1",
            "http://user@example.invalid:5244/base/api/auth/login",
        ] {
            assert!(!allowed(target));
        }
        let login = url::Url::parse("http://example.invalid/api/auth/login").unwrap();
        for base in [
            "https://example.invalid",
            "ftp://example.invalid",
            "http:example.invalid",
            "http:///example.invalid",
            "http://example.invalid#fragment",
            "http://example.invalid?query",
            "http://user:pass@example.invalid",
        ] {
            assert!(!allowed_api_target(base, &login));
        }
        let secure = url::Url::parse("https://example.invalid/api/auth/login").unwrap();
        assert!(allowed_api_target("https://example.invalid/", &secure));
    }
}
