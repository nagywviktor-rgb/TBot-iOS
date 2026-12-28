use super::task::{guarded, CrawlError, CrawlResult, Signal};
use super::util::encode_uri_component;
use crate::engine::net::Route;
use crate::engine::Shared;
use bytes::Bytes;
use http::HeaderMap;
use serde_json::Value;
use std::time::Duration;

pub const CRAWLER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

pub fn axios_config_headers() -> Vec<(String, String)> {
    vec![
        ("User-Agent".into(), CRAWLER_UA.into()),
        ("Accept".into(), "application/json, text/plain, */*".into()),
        ("Accept-Language".into(), "zh-CN,zh;q=0.9".into()),
        ("Origin".into(), "https://www.0bt0.com".into()),
        ("Referer".into(), "https://www.0bt0.com/".into()),
    ]
}

const MAX_BODY: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug)]
pub enum Body {
    Json(Value),
}

#[derive(Clone, Debug)]
pub struct Req {
    pub method: http::Method,
    pub url: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Option<Body>,
    pub timeout_ms: u64,
    pub accept_any_status: bool,
    pub parse_json: bool,
    pub max_bytes: Option<usize>,
    pub route: Option<Route>,
}

impl Req {
    pub fn get(url: impl Into<String>) -> Self {
        Req {
            method: http::Method::GET,
            url: url.into(),
            query: Vec::new(),
            headers: Vec::new(),
            body: None,
            timeout_ms: 15_000,
            accept_any_status: false,
            parse_json: true,
            max_bytes: None,
            route: None,
        }
    }
    pub fn post_json(url: impl Into<String>, body: Value) -> Self {
        let mut req = Req::get(url);
        req.method = http::Method::POST;
        req.body = Some(Body::Json(body));
        req
    }
    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        let value = value.into();
        if let Some(existing) = self
            .headers
            .iter_mut()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
        {
            existing.1 = value;
        } else {
            self.headers.push((name.to_string(), value));
        }
        self
    }
    pub fn headers(mut self, headers: Vec<(String, String)>) -> Self {
        for (name, value) in headers {
            self = self.header(&name, value);
        }
        self
    }
    pub fn timeout(mut self, ms: u64) -> Self {
        self.timeout_ms = ms;
        self
    }
    pub fn query(mut self, key: &str, value: impl Into<String>) -> Self {
        self.query.push((key.to_string(), value.into()));
        self
    }
    pub fn text(mut self) -> Self {
        self.parse_json = false;
        self
    }
    pub fn any_status(mut self) -> Self {
        self.accept_any_status = true;
        self
    }
    pub fn route(mut self, route: Route) -> Self {
        self.route = Some(route);
        self
    }

    pub fn full_url(&self) -> String {
        if self.query.is_empty() {
            return self.url.clone();
        }
        let serialized = self
            .query
            .iter()
            .map(|(k, v)| format!("{}={}", axios_encode(k), axios_encode(v)))
            .collect::<Vec<_>>()
            .join("&");

        let base = self
            .url
            .split_once('#')
            .map_or(self.url.as_str(), |(b, _)| b);
        format!(
            "{base}{}{serialized}",
            if base.contains('?') { '&' } else { '?' }
        )
    }
}

fn axios_encode(value: &str) -> String {
    encode_uri_component(value)
        .replace("%3A", ":")
        .replace("%24", "$")
        .replace("%2C", ",")
        .replace("%20", "+")
        .replace("%5B", "[")
        .replace("%5D", "]")
}

#[derive(Clone, Debug)]
pub struct Resp {
    pub status: u16,
    pub headers: HeaderMap,
    pub url: String,
    pub body: Bytes,
    parse_json: bool,
}

impl Resp {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    pub fn data(&self) -> Value {
        body_data(&self.body, self.parse_json)
    }
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    }

    pub fn set_cookies(&self) -> Vec<String> {
        self.headers
            .get_all(http::header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok().map(str::to_string))
            .collect()
    }
    pub fn content_type(&self) -> String {
        self.header("content-type")
            .unwrap_or_default()
            .to_ascii_lowercase()
    }
}

fn body_data(body: &[u8], parse_json: bool) -> Value {
    let text = String::from_utf8_lossy(body);
    if parse_json {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
                return value;
            }
        }
    }
    Value::String(text.into_owned())
}

fn describe_transport(error: &reqwest::Error, url: &url::Url, timeout_ms: u64) -> CrawlError {
    if error.is_timeout() {
        return CrawlError::new(format!("timeout of {timeout_ms}ms exceeded")).code("ECONNABORTED");
    }
    let mut chain = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(inner) = source {
        chain.push_str(": ");
        chain.push_str(&inner.to_string());
        source = inner.source();
    }

    let chain = crate::re!(r"https?://[^\s)/?#]+[^\s)]*")
        .replace_all(&chain, |c: &regex::Captures| {
            url::Url::parse(&c[0])
                .map(|u| u.origin().ascii_serialization())
                .unwrap_or_else(|_| "(address hidden)".into())
        })
        .into_owned();
    let lower = chain.to_lowercase();
    let host = url.host_str().unwrap_or("");
    let port = url.port_or_known_default().unwrap_or(0);
    if lower.contains("dns error")
        || lower.contains("failed to lookup address")
        || lower.contains("no such host")
    {
        return CrawlError::new(format!("getaddrinfo ENOTFOUND {host}")).code("ENOTFOUND");
    }
    if lower.contains("connection refused") || lower.contains("10061") {
        return CrawlError::new(format!("connect ECONNREFUSED {host}:{port}")).code("ECONNREFUSED");
    }
    if lower.contains("certificate")
        || lower.contains("tls")
        || lower.contains("handshake")
        || lower.contains("ssl")
    {
        return CrawlError::new(format!("TLS connection failed: {chain}")).code("EPROTO");
    }
    if lower.contains("timed out") || lower.contains("10060") {
        return CrawlError::new(format!("connect ETIMEDOUT {host}:{port}")).code("ETIMEDOUT");
    }
    if lower.contains("too many redirects") || lower.contains("redirect") && lower.contains("loop")
    {
        return CrawlError::new("Maximum number of redirects exceeded")
            .code("ERR_FR_TOO_MANY_REDIRECTS");
    }
    if lower.contains("reset")
        || lower.contains("10054")
        || lower.contains("connection closed")
        || lower.contains("incomplete")
        || lower.contains("http2 error")
    {
        return CrawlError::new("socket hang up").code("ECONNRESET");
    }
    CrawlError::new(format!("network error: {chain}")).code("ERR_NETWORK")
}

fn dropped_during_handshake(error: &reqwest::Error) -> bool {
    if !error.is_connect() {
        return false;
    }
    let mut chain = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(inner) = source {
        chain.push_str(": ");
        chain.push_str(&inner.to_string());
        source = inner.source();
    }
    handshake_dropped(&chain.to_lowercase())
}

fn handshake_dropped(lower: &str) -> bool {
    lower.contains("handshake")
        && !lower.contains("certificate")
        && ["eof", "reset", "closed", "10054"]
            .iter()
            .any(|word| lower.contains(word))
}

pub(crate) fn is_dropped_handshake(error: &CrawlError) -> bool {
    error.code_is("EPROTO") && handshake_dropped(&error.message.to_lowercase())
}

pub(crate) const HANDSHAKE_RETRY_PAUSE: Duration = Duration::from_millis(500);

pub(crate) async fn retry_dropped_handshake<F, Fut>(
    deadline: Duration,
    signal: Option<&Signal>,
    attempt: F,
) -> CrawlResult<Resp>
where
    F: Fn(Duration) -> Fut,
    Fut: std::future::Future<Output = CrawlResult<Resp>>,
{
    let started = tokio::time::Instant::now();
    match attempt(deadline).await {
        Err(error) if is_dropped_handshake(&error) => {
            let left = deadline.saturating_sub(started.elapsed() + HANDSHAKE_RETRY_PAUSE);
            if left < MIN_BACKUP {
                return Err(error);
            }
            guarded(signal, async {
                tokio::time::sleep(HANDSHAKE_RETRY_PAUSE).await;
                Ok(())
            })
            .await?;
            attempt(left).await
        }
        done => done,
    }
}

pub(crate) async fn execute_with_handshake_retry(
    client: &reqwest::Client,
    request: reqwest::Request,
    timeout: Duration,
) -> Result<reqwest::Response, reqwest::Error> {
    let retry = request.try_clone();
    let started = tokio::time::Instant::now();
    match client.execute(request).await {
        Ok(response) => Ok(response),
        Err(error) => {
            let left = timeout.saturating_sub(started.elapsed());
            match retry.filter(|_| dropped_during_handshake(&error) && left >= MIN_BACKUP) {
                Some(mut retry) => {
                    *retry.timeout_mut() = Some(left);
                    client.execute(retry).await
                }
                None => Err(error),
            }
        }
    }
}

pub fn status_error(resp: &Resp) -> CrawlError {
    let status = resp.status;
    CrawlError {
        message: format!("Request failed with status code {status}"),
        code: Some(
            if status >= 500 {
                "ERR_BAD_RESPONSE"
            } else {
                "ERR_BAD_REQUEST"
            }
            .into(),
        ),
        status: Some(status),
        data: Some(Box::new(resp.data())),
        retry_after: resp.header("retry-after"),
        has_response: true,
        ..Default::default()
    }
}

pub async fn send(
    engine: &Shared,
    source: Option<&str>,
    req: Req,
    signal: Option<&Signal>,
) -> CrawlResult<Resp> {
    send_copy(engine, source, req, signal, false).await
}

pub async fn warm_connection(engine: &Shared, source: &str, origin: &str) {
    let Ok(url) = url::Url::parse(origin).and_then(|url| url.join("/robots.txt")) else {
        return;
    };
    let Ok(client) = engine.net.source_client(&url, source, None, false).await else {
        return;
    };
    let asked = std::time::Instant::now();
    let answer = client
        .head(url)
        .header("User-Agent", CRAWLER_UA)
        .timeout(Duration::from_secs(5))
        .send()
        .await;
    super::request_log::profile(|| {
        format!(
            "warm source={source:?} ms={} status={:?}",
            asked.elapsed().as_millis(),
            answer
                .as_ref()
                .map(|a| a.status().as_u16())
                .map_err(|e| e.to_string())
        )
    });
}

pub(crate) fn requested_route(_engine: &Shared, req: &Req) -> Option<Route> {
    req.route
}

pub(crate) async fn send_copy(
    engine: &Shared,
    source: Option<&str>,
    req: Req,
    signal: Option<&Signal>,
    backup: bool,
) -> CrawlResult<Resp> {
    let full = req.full_url();
    let url = url::Url::parse(&full)
        .map_err(|_| CrawlError::new(format!("Invalid URL: {full}")).code("ERR_INVALID_URL"))?;
    let route = requested_route(engine, &req);
    let client = match (source, route) {
        (Some(source), route) => engine.net.source_client(&url, source, route, backup).await,
        (None, Some(route)) => engine.net.client_via(route, &url).await,
        (None, None) => engine.net.client(&url, None).await,
    }
    .map_err(CrawlError::new)?;
    let method = req.method.clone();
    logged(
        engine,
        source,
        &url,
        method.as_str(),
        backup,
        send_with(&client, req, url.clone(), signal),
    )
    .await
}

pub(crate) async fn logged(
    engine: &Shared,
    source: Option<&str>,
    url: &url::Url,
    method: &str,
    backup: bool,
    work: impl std::future::Future<Output = CrawlResult<Resp>>,
) -> CrawlResult<Resp> {
    let Some(source) = source else {
        return work.await;
    };
    let request =
        super::request_log::Request::start(&engine.paths.engine, source, url, method, backup);
    let result = work.await;
    request.finish(result.as_ref().map(|resp| (resp.status, resp.body.len())));
    result
}

const MIN_BACKUP: Duration = Duration::from_secs(1);

pub async fn hedged<F, Fut, T>(
    backup_after: Duration,
    deadline: Duration,
    attempt: F,
) -> CrawlResult<T>
where
    F: Fn(Duration, bool) -> Fut,
    Fut: std::future::Future<Output = CrawlResult<T>>,
{
    race_copies(backup_after, deadline, false, attempt).await
}

pub async fn hedged_on_another_route<F, Fut, T>(
    backup_after: Duration,
    deadline: Duration,
    attempt: F,
) -> CrawlResult<T>
where
    F: Fn(Duration, bool) -> Fut,
    Fut: std::future::Future<Output = CrawlResult<T>>,
{
    race_copies(backup_after, deadline, true, attempt).await
}

fn another_route_may_answer(error: &CrawlError) -> bool {
    if error.code_is("TBOT_CANCELLED")
        || error.code_is("ABORT_ERR")
        || super::scheduler::is_rate_limit_error(error)
    {
        return false;
    }

    if error.code_is("TBOT_INVALID_SOURCE_BODY") {
        return true;
    }
    let challenged = || {
        error
            .data
            .as_deref()
            .and_then(Value::as_str)
            .is_some_and(waf::looks_like_waf_html)
    };
    match error.status {
        Some(status) => status >= 500 || status == 403 && challenged(),
        None => !error.has_response,
    }
}

async fn race_copies<F, Fut, T>(
    backup_after: Duration,
    deadline: Duration,
    another_route: bool,
    attempt: F,
) -> CrawlResult<T>
where
    F: Fn(Duration, bool) -> Fut,
    Fut: std::future::Future<Output = CrawlResult<T>>,
{
    let backup_may_answer = |error: &CrawlError| {
        if another_route {
            another_route_may_answer(error)
        } else {
            error.code_is("TBOT_INVALID_SOURCE_BODY")
                && !super::scheduler::is_rate_limit_error(error)
                || super::scheduler::is_retryable_error(error)
        }
    };
    let started = tokio::time::Instant::now();
    let first = attempt(deadline, false);
    tokio::pin!(first);
    tokio::select! {
        result = &mut first => match result {
            Err(error) if another_route && backup_may_answer(&error) => {
                let left = deadline.saturating_sub(started.elapsed());
                if left < MIN_BACKUP {
                    return Err(error);
                }
                return attempt(left, true).await.map_err(|_| error);
            }
            done => return done,
        },
        _ = tokio::time::sleep(backup_after) => {}
    }
    let left = deadline.saturating_sub(started.elapsed());
    if left < MIN_BACKUP {
        return first.await;
    }
    let backup = attempt(left, true);
    tokio::pin!(backup);

    tokio::select! {
        result = &mut first => match result {
            Err(error) if backup_may_answer(&error) => backup.await.map_err(|_| error),
            done => done,
        },
        result = &mut backup => match result {
            Ok(resp) => Ok(resp),
            Err(_) => first.await,
        },
    }
}

pub async fn send_with(
    client: &reqwest::Client,
    req: Req,
    url: url::Url,
    signal: Option<&Signal>,
) -> CrawlResult<Resp> {
    let timeout_ms = req.timeout_ms.max(1);
    let parse_json = req.parse_json;
    let accept_any = req.accept_any_status;
    let cap = req.max_bytes.unwrap_or(MAX_BODY);
    let work = async {
        let mut builder = client
            .request(req.method.clone(), url.clone())
            .timeout(Duration::from_millis(timeout_ms));
        for (name, value) in &req.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        match &req.body {
            Some(Body::Json(value)) => {
                if !req
                    .headers
                    .iter()
                    .any(|(n, _)| n.eq_ignore_ascii_case("content-type"))
                {
                    builder = builder.header("Content-Type", "application/json");
                }
                builder = builder.body(value.to_string());
            }
            None => {}
        }
        let request = builder
            .build()
            .map_err(|e| describe_transport(&e, &url, timeout_ms))?;
        let response =
            execute_with_handshake_retry(client, request, Duration::from_millis(timeout_ms))
                .await
                .map_err(|e| describe_transport(&e, &url, timeout_ms))?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let final_url = response.url().to_string();
        let mut collected = Vec::new();
        let mut response = response;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| describe_transport(&e, &url, timeout_ms))?
        {
            collected.extend_from_slice(&chunk);
            if collected.len() > cap {
                return Err(
                    CrawlError::new(format!("maxContentLength size of {cap} exceeded"))
                        .code("ERR_BAD_RESPONSE"),
                );
            }
        }
        let resp = Resp {
            status,
            headers,
            url: final_url,
            body: Bytes::from(collected),
            parse_json,
        };
        if !accept_any && !(200..300).contains(&status) {
            return Err(status_error(&resp));
        }
        if (200..300).contains(&status) {
            super::task::note_fetch_progress();
        }
        Ok(resp)
    };
    guarded(signal, work).await
}

pub mod waf {
    use crate::engine::search::task::CrawlError;
    use crate::engine::search::util::{iso, now_ms};
    use once_cell::sync::Lazy;
    use parking_lot::Mutex;
    use std::collections::HashMap;

    static COOLDOWNS: Lazy<Mutex<HashMap<String, i64>>> = Lazy::new(|| Mutex::new(HashMap::new()));

    pub fn looks_like_waf_html(html: &str) -> bool {
        if html.is_empty() {
            return false;
        }
        crate::re!(r"(?i)<title>\s*attention required[^<]*</title>").is_match(html)
            || crate::re!(r"(?i)checking your browser before accessing").is_match(html)
            || crate::re!(r"(?i)enable javascript and cookies to continue").is_match(html)
            || crate::re!(r"(?i)(?-u:\b)cloudflare\s+ray\s+id(?-u:\b)").is_match(html)
            || crate::re!(r"(?i)error\s+1015[\s:-]*(?:you are being )?rate.?limited").is_match(html)
            || crate::re!(r"(?i)cf-error-details").is_match(html)
            || crate::re!(r"(?i)cf-challenge|cf-browser-verification|__cf_chl").is_match(html)
    }

    pub fn check_waf_response(source: &str, html: &str, log: &dyn Fn(&str)) -> bool {
        check_waf_response_at(source, html, now_ms(), log)
    }

    pub(super) fn check_waf_response_at(
        source: &str,
        html: &str,
        now: i64,
        log: &dyn Fn(&str),
    ) -> bool {
        if !looks_like_waf_html(html) {
            return false;
        }
        log(&format!(
            "[WAF] Cloudflare block detected for {source}. Setting 60s cooldown."
        ));
        COOLDOWNS.lock().insert(source.to_string(), now + 60_000);
        true
    }

    pub fn is_waf_cooldown(source: &str, log: &dyn Fn(&str)) -> bool {
        is_waf_cooldown_at(source, now_ms(), log)
    }

    pub(super) fn is_waf_cooldown_at(source: &str, now: i64, log: &dyn Fn(&str)) -> bool {
        cooldown_error_at(source, now, log).is_some()
    }

    pub const COOLDOWN_CODE: &str = "TBOT_WAF_COOLDOWN";

    pub fn cooldown_error(source: &str, log: &dyn Fn(&str)) -> Option<CrawlError> {
        cooldown_error_at(source, now_ms(), log)
    }

    pub(super) fn cooldown_error_at(
        source: &str,
        now: i64,
        log: &dyn Fn(&str),
    ) -> Option<CrawlError> {
        let until = COOLDOWNS
            .lock()
            .get(source)
            .copied()
            .filter(|until| now < *until)?;

        let remain = (until - now + 999) / 1000;
        log(&format!(
            "[WAF] Skipping {source} due to active WAF cooldown ({remain}s remaining)."
        ));
        let mut err = CrawlError::new(format!("{source} paused for {remain}s after the site rate-limited or blocked it. Search again after that."))
            .code(COOLDOWN_CODE)
            .rate_limited();
        err.data = Some(Box::new(
            serde_json::json!({ "limit": { "resetAt": iso(until) } }),
        ));
        Some(err)
    }
}
