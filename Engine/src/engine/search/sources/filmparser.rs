use super::runtime::{self, map_limit, row_of, AdapterOpts, Transport};
use crate::engine::credentials::FILMPARSER_SOURCE;
use crate::engine::jsv;
use crate::engine::net::Route;
use crate::engine::search::http::{Req, Resp};
use crate::engine::search::task::{CrawlError, CrawlResult, Signal};
use crate::engine::search::util::{
    encode_uri_component, js_string, sha256_hex, str_or_empty, strip_marks, truthy, Row,
};
use crate::engine::search::Log;
use crate::engine::shared;
use crate::engine::Shared;
use futures::future::{BoxFuture, FutureExt};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub const BASE: &str = "https://www.filmparser.xyz";
mod douban;
pub use douban::try_rows as try_douban_rows;

fn normalize(text: &str) -> String {
    let lower = strip_marks(text).to_lowercase();
    crate::re!(r"[^\p{L}\p{N}]")
        .replace_all(&lower, "")
        .into_owned()
}

fn strip_season(text: &str) -> String {
    let a = crate::re!(r"\s*第[零一二三四五六七八九十百两0-9]+季.*$").replace(text, "");
    crate::re!(r"(?i)\s+Season\s*[0-9]+.*$")
        .replace(&a, "")
        .trim()
        .to_string()
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|v| truthy(v))
                .map(|v| js_string(Some(v)))
                .collect()
        })
        .unwrap_or_default()
}

pub fn matches_title(row: &Value, identity: Option<&Value>, query: &str) -> bool {
    let id = identity.cloned().unwrap_or(Value::Null);
    let media = id.get("mediaType").and_then(Value::as_str).unwrap_or("");
    let kind = jsv::number(row.get("type"));
    if media == "movie" && kind == 2.0 {
        return false;
    }
    if media == "tv" && kind == 1.0 {
        return false;
    }
    if jsv::truthy(id.get("imdbId"))
        && row.get("IMDB_number").is_some()
        && row.get("IMDB_number") == id.get("imdbId")
    {
        return true;
    }
    let mut aliases: Vec<String> = Vec::new();
    for v in [
        Some(&json!(query)),
        id.get("title"),
        id.get("originalTitle"),
    ] {
        if jsv::truthy(v) {
            aliases.push(jsv::string(v));
        }
    }
    aliases.extend(strings(id.get("aliases")));
    aliases.extend(strings(id.get("searchAliases")));
    let mut names = vec![
        str_or_empty(row.get("title")),
        str_or_empty(row.get("otitle")),
    ];
    names.extend(
        crate::re!(r"[,，/]")
            .split(&str_or_empty(row.get("alias")))
            .map(str::to_string),
    );
    let names: Vec<String> = names
        .iter()
        .map(|n| normalize(&strip_season(n)))
        .filter(|s| !s.is_empty())
        .collect();
    let wanted: Vec<String> = aliases
        .iter()
        .map(|a| normalize(&strip_season(a)))
        .filter(|s| !s.is_empty())
        .collect();
    if names.is_empty() || wanted.is_empty() || !names.iter().any(|n| wanted.contains(n)) {
        return false;
    }
    let want = jsv::number(id.get("year"));
    let actual = jsv::number(row.get("years"));
    if want == 0.0 || want.is_nan() || actual == 0.0 || actual.is_nan() {
        return true;
    }

    if media == "tv" {
        actual >= want
    } else {
        actual == want
    }
}

fn has_han(text: &str) -> bool {
    crate::re!(r"[\u{3400}-\u{9fff}]").is_match(text)
}

pub fn bilingual_keywords(
    keywords: &[String],
    identity: Option<&Value>,
    chinese_query: Option<&str>,
) -> Vec<String> {
    let id = identity.cloned().unwrap_or(Value::Null);
    let mut raw: Vec<String> = keywords.to_vec();
    raw.extend(id.get("title").and_then(Value::as_str).map(str::to_string));
    raw.extend(chinese_query.map(str::to_string));
    for key in ["searchAliases", "aliases"] {
        if let Some(values) = id.get(key).and_then(Value::as_array) {
            raw.extend(values.iter().filter_map(Value::as_str).map(str::to_string));
        }
    }
    let candidates: Vec<String> = raw
        .iter()
        .map(|v| {
            crate::re!(r"\s*\((?:19|20)[0-9]{2}\)\s*$")
                .replace(v, "")
                .trim()
                .to_string()
        })
        .filter(|v| !v.is_empty())
        .collect();
    let original = candidates.iter().find(|v| !has_han(v)).cloned();
    let chinese = chinese_query
        .map(str::to_string)
        .into_iter()
        .chain(candidates.iter().cloned())
        .find(|v| has_han(v));
    let mut out: Vec<String> = Vec::new();
    let mut list = vec![original.clone(), chinese.clone()];
    if original.is_none() && chinese.is_none() {
        list.push(candidates.first().cloned());
    }
    for value in list.into_iter().flatten() {
        if !value.is_empty() && !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

fn fail(message: &str, status: u16) -> CrawlError {
    let error = CrawlError::new(message);
    if status > 0 {
        error.status(status)
    } else {
        error
    }
}

#[derive(Clone)]
struct Session {
    cookie: String,
    user: Value,
    credential_key: String,
    generation: u64,
}

#[derive(Default)]
struct Pacing {
    last: i64,
    cooldown_until: i64,
}

#[derive(Default)]
struct Auth {
    session: Option<Session>,
    credential_key: String,
    expires: i64,
    generation: u64,
}

fn session_ttl(cookies: &[String], now: i64, fallback: i64) -> i64 {
    const MAX: i64 = 7 * 24 * 60 * 60 * 1000;
    cookies
        .iter()
        .filter_map(|cookie| {
            let attrs: Vec<_> = cookie
                .split(';')
                .skip(1)
                .filter_map(|part| part.trim().split_once('='))
                .collect();
            let age = attrs
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("max-age"))
                .and_then(|(_, value)| value.trim().parse::<i64>().ok())
                .map(|s| s.saturating_mul(1000));
            age.or_else(|| {
                attrs
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case("expires"))
                    .and_then(|(_, value)| httpdate::parse_http_date(value.trim()).ok())
                    .map(|at| {
                        at.duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
                            .unwrap_or(0)
                            .saturating_sub(now)
                    })
            })
        })
        .min()
        .map(|ttl| {
            let ttl = ttl.clamp(0, MAX);
            ttl - (ttl / 10).min(5 * 60 * 1000)
        })
        .unwrap_or(fallback.clamp(0, MAX))
}

pub type Credentials = Arc<dyn Fn() -> Value + Send + Sync>;

pub struct Client {
    base: String,
    request: Transport,
    credentials: Credentials,
    interval_ms: i64,
    session_ttl_ms: i64,
    tail: tokio::sync::Mutex<Pacing>,
    login_tail: tokio::sync::Mutex<()>,
    auth: Mutex<Auth>,
}

fn account_of(values: &Value) -> CrawlResult<(String, String)> {
    let email = str_or_empty(values.get("email"));
    let password = str_or_empty(values.get("password"));
    if email.is_empty() || password.is_empty() {
        return Err(fail(
            "Filmparser is not configured. Check the email, password and signing key in Settings.",
            401,
        ));
    }
    if str_or_empty(values.get("signingKey")).trim().is_empty() {
        return Err(CrawlError::new(
            "Set the Filmparser signing key in Settings.",
        ));
    }
    Ok((email, password))
}

fn fingerprint(value: &Value) -> String {
    let value = if value.is_object() {
        value.clone()
    } else {
        json!({})
    };
    sha256_hex(&value.to_string())
}

fn wait_with(signal: Option<&Signal>, ms: i64) -> BoxFuture<'_, CrawlResult<()>> {
    async move {
        runtime::race2(signal, None, async {
            tokio::time::sleep(std::time::Duration::from_millis(ms as u64)).await;
            Ok(())
        })
        .await
    }
    .boxed()
}

impl Client {
    pub fn new(
        base: &str,
        request: Transport,
        credentials: Credentials,
        interval_ms: i64,
        session_ttl_ms: i64,
    ) -> Client {
        Client {
            base: base.to_string(),
            request,
            credentials,
            interval_ms,
            session_ttl_ms,
            tail: tokio::sync::Mutex::new(Pacing::default()),
            login_tail: tokio::sync::Mutex::new(()),
            auth: Mutex::new(Auth::default()),
        }
    }

    async fn call(
        &self,
        req: Req,
        signal: Option<&Signal>,
        account_key: Option<&str>,
        session: Option<&Session>,
    ) -> CrawlResult<Resp> {
        let retire_key = account_key
            .map(str::to_owned)
            .unwrap_or_else(|| self.auth.lock().credential_key.clone());
        let generation = session
            .map(|s| s.generation)
            .unwrap_or_else(|| self.auth.lock().generation);
        let retire = || {
            let mut auth = self.auth.lock();
            if auth.credential_key == retire_key && auth.generation == generation {
                auth.session = None;
            }
        };

        loop {
            let mut pacing =
                runtime::race2(signal, None, async { Ok(self.tail.lock().await) }).await?;
            cancellation_of(signal)?;
            if runtime::now() < pacing.cooldown_until {
                return Err(fail(
                    "Filmparser is cooling down after a rate limit; try later.",
                    429,
                ));
            }
            let delay = (self.interval_ms - (runtime::now() - pacing.last)).max(0);
            if delay == 0 {
                if account_key.is_some_and(|key| fingerprint(&(self.credentials)()) != key) {
                    return Err(fail("Filmparser account changed; search again.", 401));
                }
                pacing.last = runtime::now();
                break;
            }
            drop(pacing);
            wait_with(signal, delay).await?;
        }
        let req = req
            .timeout(30_000)
            .header("Origin", BASE)
            .header("Referer", format!("{BASE}/"))
            .header("Content-Type", "application/json");
        let outcome = runtime::race2(signal, None, (self.request)(req, signal.cloned()))
            .await
            .and_then(|response| {
                if [401, 403, 429].contains(&response.status) {
                    let mut error = fail("HTTP rejection", response.status);
                    error.retry_after = response
                        .headers
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    Err(error)
                } else {
                    Ok(response)
                }
            });

        if let Err(error) = &outcome {
            if error.status == Some(429) {
                let retry = error.retry_after.clone().unwrap_or_default();
                let delay = if crate::re!(r"^[0-9]+(?:\.[0-9]+)?$").is_match(&retry) {
                    retry
                        .parse::<f64>()
                        .map(|s| (s * 1000.0) as i64)
                        .unwrap_or(0)
                } else {
                    crate::engine::search::util::parse_date(&retry)
                        .map(|ms| ms - runtime::now())
                        .unwrap_or(0)
                };

                let mut pacing = self.tail.lock().await;
                pacing.cooldown_until = pacing
                    .cooldown_until
                    .max(runtime::now().saturating_add(delay.clamp(60_000, 24 * 60 * 60_000)));
            }
        }
        cancellation_of(signal)?;
        if account_key.is_some_and(|key| fingerprint(&(self.credentials)()) != key) {
            return Err(fail("Filmparser account changed; search again.", 401));
        }
        let response = match outcome {
            Ok(response) => response,
            Err(error) => {
                cancellation_of(signal)?;
                let status = error.status.unwrap_or(0);
                if status == 401
                    || (status == 403
                        && (session.is_none()
                            || rejection_reason(error.data.as_deref()) == "Session expired."))
                {
                    retire();
                }

                let message = if status == 429 {
                    "Filmparser rate limit reached; try later.".to_string()
                } else if status == 401 || status == 403 {
                    let stage = if session.is_some() {
                        "details"
                    } else if account_key.is_some() {
                        "login"
                    } else {
                        "search"
                    };
                    let reason = rejection_reason(error.data.as_deref());
                    format!("Filmparser rejected {stage} (HTTP {status}). {reason}")
                } else {
                    unreachable_message(&error)
                };
                return Err(fail(&message, status));
            }
        };
        cancellation_of(signal)?;
        if response.data().get("success") != Some(&Value::Bool(true)) {
            retire();
            let status = if response.status == 200 {
                403
            } else {
                response.status
            };
            return Err(fail(
                "Filmparser could not complete the request. Check your account and site access.",
                status,
            ));
        }
        Ok(response)
    }

    pub async fn login(&self, signal: Option<&Signal>) -> CrawlResult<()> {
        let _turn =
            runtime::race2(signal, None, async { Ok(self.login_tail.lock().await) }).await?;
        self.authenticate(signal, None).await.map(|_| ())
    }

    pub fn require_account(&self) -> CrawlResult<()> {
        account_of(&(self.credentials)()).map(|_| ())
    }

    async fn authenticate(
        &self,
        signal: Option<&Signal>,
        expected_key: Option<&str>,
    ) -> CrawlResult<(Session, bool)> {
        cancellation_of(signal)?;
        let values = (self.credentials)();
        let (email, password) = account_of(&values)?;
        let key = fingerprint(&values);

        if expected_key.is_some_and(|expected| expected != key) {
            return Err(fail("Filmparser account changed; search again.", 401));
        }
        {
            let mut auth = self.auth.lock();
            if let Some(session) = &auth.session {
                if key == auth.credential_key && runtime::now() < auth.expires {
                    return Ok((session.clone(), true));
                }
            }
            auth.session = None;
        }
        let req = Req::post_json(
            format!("{}/api/auth/login", self.base),
            json!({ "email": email, "password": password }),
        )
        .route(Route::Direct);
        let response = self.call(req, signal, Some(&key), None).await?;
        if fingerprint(&(self.credentials)()) != key {
            return Err(fail("Filmparser account changed; search again.", 401));
        }
        let cookie = response
            .set_cookies()
            .iter()
            .map(|c| c.split(';').next().unwrap_or("").to_string())
            .collect::<Vec<_>>()
            .join("; ");
        let user = response.data().get("user").cloned().unwrap_or(Value::Null);
        if cookie.is_empty() || !jsv::truthy(user.get("id")) || !jsv::truthy(user.get("email")) {
            return Err(CrawlError::new(
                "Filmparser login did not return a valid session.",
            ));
        }
        let mut auth = self.auth.lock();
        auth.generation += 1;
        let session = Session {
            cookie,
            user,
            credential_key: key.clone(),
            generation: auth.generation,
        };
        auth.session = Some(session.clone());
        auth.credential_key = key;
        let now = runtime::now();
        auth.expires = now.saturating_add(session_ttl(
            &response.set_cookies(),
            now,
            self.session_ttl_ms,
        ));
        Ok((session, false))
    }

    pub async fn search(
        &self,
        query: &str,
        page: u32,
        signal: Option<&Signal>,
    ) -> CrawlResult<Value> {
        let url = format!(
            "{}/api/search?sb={}&page={page}&limit=24",
            self.base,
            encode_uri_component(query)
        );
        Ok(self
            .call(Req::get(url).route(Route::Direct), signal, None, None)
            .await?
            .data())
    }

    pub async fn detail(&self, id: &str, signal: Option<&Signal>) -> CrawlResult<Value> {
        if !crate::re!(r"^[0-9]+$").is_match(id) {
            return Err(CrawlError::new("Invalid Filmparser title reference."));
        }
        let (mut auth, reused) = {
            let _turn =
                runtime::race2(signal, None, async { Ok(self.login_tail.lock().await) }).await?;
            self.authenticate(signal, None).await?
        };
        let account_key = auth.credential_key.clone();
        for attempt in 0..=1 {
            let token = signed_api_token(
                &runtime::now().to_string(),
                (self.credentials)()["signingKey"].as_str().unwrap_or(""),
            )?;

            let req = Req::post_json(
                format!("{}/api/parse", self.base),
                json!({ "url": format!("https://web5.mukaku.com/mv/{id}"), "forceRefresh": false }),
            )
            .route(Route::Direct)
            .header("Cookie", auth.cookie.clone())
            .header("x-api-token", token)
            .header("x-user-id", js_string(auth.user.get("id")))
            .header("x-user-email", js_string(auth.user.get("email")));
            let response = self
                .call(req, signal, Some(&account_key), Some(&auth))
                .await;
            cancellation_of(signal)?;
            if fingerprint(&(self.credentials)()) != account_key {
                return Err(fail("Filmparser account changed; search again.", 401));
            }
            match response {
                Err(error)
                    if attempt == 0
                        && reused
                        && (error.status == Some(401)
                            || error.message.contains("Session expired.")) =>
                {
                    let _turn =
                        runtime::race2(signal, None, async { Ok(self.login_tail.lock().await) })
                            .await?;
                    cancellation_of(signal)?;
                    if fingerprint(&(self.credentials)()) != account_key {
                        return Err(fail("Filmparser account changed; search again.", 401));
                    }
                    auth = self.authenticate(signal, Some(&account_key)).await?.0;
                }
                other => {
                    return other.map(|response| {
                        response.data().get("data").cloned().unwrap_or(Value::Null)
                    })
                }
            }
        }
        unreachable!("detail has at most two attempts")
    }
}

#[test]
fn account_rejection_reasons_are_redacted() {
    assert_eq!(
        rejection_reason(Some(&json!({"error":"session expired for private user"}))),
        "Session expired."
    );
    assert_eq!(rejection_reason(Some(&json!({"error":"private user"}))), "");
    assert_eq!(
        rejection_reason(Some(&json!({"message":"quota exceeded"}))),
        "Account quota exhausted."
    );
}

// Never propagate raw account responses or session data to the status UI.
fn rejection_reason(body: Option<&Value>) -> &'static str {
    let Some(body) = body else { return "" };
    if body.as_str().is_some_and(runtime::is_challenge) {
        return "Site verification required.";
    }
    let text = ["message", "error", "detail", "msg"]
        .iter()
        .filter_map(|k| body[*k].as_str())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let mentions = |words: &[&str]| words.iter().any(|w| text.contains(w));
    if mentions(&["quota", "limit reached", "次数", "额度", "上限"]) {
        "Account quota exhausted."
    } else if mentions(&["membership", "subscription", "vip", "会员", "权限", "积分"]) {
        "Account permission required."
    } else if mentions(&["captcha", "human verification", "验证码", "人机验证"]) {
        "Site verification required."
    } else if mentions(&["token", "签名", "signature", "密钥", "令牌"]) {
        "Request authorization rejected."
    } else if mentions(&["session", "login", "登录"]) {
        "Session expired."
    } else {
        ""
    }
}

fn signed_api_token(timestamp: &str, key: &str) -> CrawlResult<String> {
    if key.is_empty() {
        return Err(CrawlError::new(
            "Set the Filmparser signing key in Settings.",
        ));
    }
    use base64::Engine;
    use hmac::{Hmac, Mac};
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(key.as_bytes())
        .map_err(|e| CrawlError::new(e.to_string()))?;
    mac.update(timestamp.as_bytes());
    let signature = hex::encode(mac.finalize().into_bytes());
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("{timestamp}.{signature}")))
}

fn unreachable_message(error: &CrawlError) -> String {
    let status = error.status.unwrap_or(0);
    let reason = if ["ETIMEDOUT", "ECONNABORTED"]
        .iter()
        .any(|code| error.code_is(code))
    {
        "the connection timed out".to_string()
    } else if error.code_is("ENOTFOUND") {
        "the site address could not be found".to_string()
    } else if ["ECONNREFUSED", "ECONNRESET"]
        .iter()
        .any(|code| error.code_is(code))
    {
        "the connection was refused or dropped".to_string()
    } else if error.code_is("EPROTO") {
        "the secure connection failed".to_string()
    } else if status >= 500 {
        format!("the site or network route answered HTTP {status}")
    } else if status > 0 {
        format!("the site answered HTTP {status}")
    } else {
        String::new()
    };
    if reason.is_empty() {
        "Filmparser could not be reached.".into()
    } else {
        format!("Filmparser could not be reached: {reason}.")
    }
}

fn cancellation_of(signal: Option<&Signal>) -> CrawlResult<()> {
    match signal {
        Some(signal) => signal.throw_if_aborted(),
        None => Ok(()),
    }
}

fn saved_credentials(engine: &Shared) -> Value {
    json!({
        "email": crate::engine::credentials::value(engine, "filmparser", "email"),
        "signingKey":crate::engine::credentials::value(engine,"filmparser","signingKey"),
        "password": crate::engine::credentials::value(engine, "filmparser", "password"),
    })
}

fn filmparser_transport(engine: &Shared) -> Transport {
    let engine = engine.clone();
    Arc::new(move |req, signal| {
        let engine = engine.clone();

        async move {
            runtime::request_with(&engine, FILMPARSER_SOURCE, req, signal.as_ref(), true).await
        }
        .boxed()
    })
}

pub fn default_client(engine: &Shared) -> Arc<Client> {
    let weak = Arc::downgrade(engine);
    engine.ext(|| {
        let transport_engine = weak.clone();
        let transport: Transport = Arc::new(move |req, signal| {
            let Some(engine) = transport_engine.upgrade() else {
                return async { Err(CrawlError::new("Engine closed")) }.boxed();
            };

            async move {
                runtime::request_with(&engine, FILMPARSER_SOURCE, req, signal.as_ref(), true).await
            }
            .boxed()
        });
        let cred_engine = weak;
        let credentials: Credentials = Arc::new(move || {
            cred_engine
                .upgrade()
                .map(|engine| saved_credentials(&engine))
                .unwrap_or_else(|| json!({}))
        });
        Client::new(BASE, transport, credentials, 0, 15 * 60 * 1000)
    })
}

pub async fn release_rows(detail: &Value, media_type: Option<&str>) -> CrawlResult<Vec<Row>> {
    let online = detail.get("online_resources").filter(|v| truthy(v));
    if detail
        .get("seeds")
        .and_then(Value::as_object)
        .is_some_and(|groups| groups.values().any(|v| !v.is_array()))
    {
        return Err(CrawlError::new(
            "Filmparser grouped release list has changed or is unavailable.",
        ));
    }
    if !detail.is_object()
        || (!detail.get("all_seeds").is_some_and(Value::is_array)
            && !detail.get("seeds").is_some_and(Value::is_object)
            && online.is_none())
    {
        return Err(CrawlError::new(
            "Filmparser release list has changed or is unavailable.",
        ));
    }
    let tv = media_type == Some("tv") || jsv::number(detail.get("type")) == 2.0;
    let category = if tv { "TV Shows" } else { "Movies" };
    let mut rows = Vec::new();

    let grouped = detail
        .get("seeds")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|g| g.values())
        .filter_map(Value::as_array)
        .flatten();
    let mut magnets = HashSet::new();
    for seed in detail
        .get("all_seeds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .chain(grouped)
    {
        let Some(zname) = seed.get("zname").and_then(Value::as_str) else {
            continue;
        };
        let zlink = str_or_empty(seed.get("zlink"));
        if !crate::re!(r"(?i)^magnet:\?").is_match(&zlink)
            || !magnets.insert((zname.trim().to_string(), zlink.clone()))
        {
            continue;
        }
        rows.push(row_of(json!({
            "title": zname.trim(),
            "magnet_link": zlink,
            "size_text": str_or_empty(seed.get("zsize")),
            "source": FILMPARSER_SOURCE,
            "category": category,
            "published_date": seed.get("ezt").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null),
        })));
    }

    let mut seen = HashSet::new();
    if let Some(Value::Object(groups)) = online {
        for group in groups.values() {
            let Some(shares) = group.as_array() else {
                continue;
            };
            for share in shares {
                let safe = shared::call(
                    "resource-type.safeUrl",
                    json!([share.get("link").cloned().unwrap_or(Value::Null)]),
                )
                .await
                .unwrap_or(Value::Null);
                let title = str_or_empty(
                    share
                        .get("seed_name")
                        .filter(|v| truthy(v))
                        .or(detail.get("title")),
                )
                .trim()
                .to_string();
                let href = match &safe {
                    Value::String(s) => s.clone(),
                    Value::Object(o) => js_string(o.get("href")),
                    _ => String::new(),
                };
                let Ok(mut url) = url::Url::parse(&href) else {
                    continue;
                };
                if title.is_empty() {
                    continue;
                }
                let param = |url: &url::Url, key: &str| {
                    url.query_pairs()
                        .find(|(k, _)| k == key)
                        .map(|(_, v)| v.into_owned())
                        .filter(|v| !v.is_empty())
                };
                let code = share
                    .get("code")
                    .filter(|v| truthy(v))
                    .map(|v| js_string(Some(v)))
                    .or_else(|| param(&url, "password"))
                    .or_else(|| param(&url, "pwd"))
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                let is_115 = shared::call("resource-type.is115Share", json!([url.as_str()]))
                    .await
                    .ok()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if is_115 && !code.is_empty() {
                    let mut pairs: Vec<(String, String)> = Vec::new();
                    let mut set = false;
                    for (k, v) in url.query_pairs() {
                        if k == "password" {
                            if !set {
                                pairs.push(("password".into(), code.clone()));
                                set = true;
                            }
                        } else {
                            pairs.push((k.into_owned(), v.into_owned()));
                        }
                    }
                    if !set {
                        pairs.push(("password".into(), code.clone()));
                    }
                    url.query_pairs_mut().clear().extend_pairs(pairs);
                }
                if !seen.insert(url.to_string()) {
                    continue;
                }
                let size = share
                    .get("size")
                    .filter(|v| truthy(v))
                    .or(share.get("zsize"));
                rows.push(row_of(json!({
                    "title": title,
                    "magnet_link": url.to_string(),
                    "source": FILMPARSER_SOURCE,
                    "resource_meta": json!({ "kind": "cloud", "code": code }).to_string(),
                    "size_text": str_or_empty(size),
                    "category": category,
                })));
            }
        }
    }
    Ok(rows)
}

pub struct AdapterState {
    pub client: Arc<Client>,
    pub seen: Mutex<HashSet<String>>,

    pub claims: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

fn idcode(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        other => js_string(other),
    }
}

pub async fn fetch_filmparser_rows(
    state: &AdapterState,
    query: &str,
    log: &Log,
    opts: &AdapterOpts,
) -> CrawlResult<Vec<Row>> {
    let signal = opts.signal.as_ref();

    state.client.require_account()?;
    let media = opts
        .identity
        .as_ref()
        .and_then(|i| i.get("mediaType"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let media = &media;
    let (steps, mut arriving) = tokio::sync::mpsc::unbounded_channel();

    let paging = async move {
        let mut signatures = HashSet::new();
        for page in 1..=50u32 {
            cancellation_of(signal)?;
            let result = state.client.search(query, page, signal).await?;
            let Some(data) = result.get("data").and_then(Value::as_array).cloned() else {
                return Err(CrawlError::new("Filmparser search format has changed."));
            };
            let signature = data
                .iter()
                .map(|row| idcode(row.get("idcode")))
                .collect::<Vec<_>>()
                .join(",");
            if !data.is_empty() && signatures.contains(&signature) {
                let _ = steps.send(PageStep::Ended(
                    page,
                    "Filmparser repeated a result page; some titles may be missing.",
                ));
                break;
            }
            signatures.insert(signature);
            let limit = jsv::number(result.get("limit"));
            let limit = if limit == 0.0 || limit.is_nan() {
                24.0
            } else {
                limit
            };
            let full = data.len() as f64 >= limit;
            let _ = steps.send(PageStep::Titles(page, data));
            if !full {
                break;
            }
            if page == 50 {
                let _ = steps.send(PageStep::Ended(
                    page,
                    "Filmparser search page limit reached.",
                ));
            }
        }
        Ok::<(), CrawlError>(())
    };

    let reading = async {
        let mut rows = Vec::new();
        while let Some(step) = arriving.recv().await {
            let (page, data) = match step {
                PageStep::Ended(page, reason) => {
                    opts.report(json!({ "pagesFetched": page, "partial": true, "reason": reason }));
                    continue;
                }
                PageStep::Titles(page, data) => (page, data),
            };
            let wanted: Vec<&Value> = data
                .iter()
                .filter(|candidate| {
                    let id = idcode(candidate.get("idcode"));
                    matches_title(candidate, opts.identity.as_ref(), query)
                        && crate::re!(r"^[0-9]+$").is_match(&id)
                        && !state.seen.lock().contains(&id)
                })
                .collect();

            let batches = map_limit(wanted, 2, |candidate: &Value, _| async move {
                let id = idcode(candidate.get("idcode"));
                cancellation_of(signal)?;
                let claim = state.claims.lock().entry(id.clone()).or_default().clone();
                let _claim = runtime::race2(signal, None, async { Ok(claim.lock().await) }).await?;
                cancellation_of(signal)?;
                if state.seen.lock().contains(&id) {
                    return Ok(Vec::new());
                }
                let detail = state.client.detail(&id, signal).await?;
                let batch = release_rows(&detail, media.as_deref()).await?;

                cancellation_of(signal)?;
                if let Some(on_rows) = &opts.on_rows {
                    on_rows(batch.clone()).await?;
                }
                cancellation_of(signal)?;
                state.seen.lock().insert(id);
                log(&format!(
                    "{FILMPARSER_SOURCE}: {} releases from {}.",
                    batch.len(),
                    jsv::string(candidate.get("title"))
                ));
                Ok(batch)
            })
            .await?;
            rows.extend(batches.into_iter().flatten());
            opts.report(json!({ "pagesFetched": page }));
        }
        Ok::<Vec<Row>, CrawlError>(rows)
    };
    futures::pin_mut!(paging, reading);
    match futures::future::select(paging, reading).await {
        futures::future::Either::Left((paged, reading)) => {
            let rows = reading.await?;
            paged?;
            Ok(rows)
        }

        futures::future::Either::Right((read, _)) => read,
    }
}

enum PageStep {
    Titles(u32, Vec<Value>),
    Ended(u32, &'static str),
}

fn validate(
    engine: Shared,
    values: Map<String, Value>,
) -> BoxFuture<'static, Result<(), (http::StatusCode, String)>> {
    async move {
        let values = Value::Object(values);
        let client = Client::new(
            BASE,
            filmparser_transport(&engine),
            Arc::new(move || values.clone()),
            0,
            15 * 60 * 1000,
        );
        client.login(None).await.map_err(|error| {
            let status = error.status.filter(|s| *s > 0).unwrap_or(500);
            (
                http::StatusCode::from_u16(status)
                    .unwrap_or(http::StatusCode::INTERNAL_SERVER_ERROR),
                error.message,
            )
        })
    }
    .boxed()
}

pub fn register() {
    crate::engine::credentials::register_validator("filmparser", validate);
}
