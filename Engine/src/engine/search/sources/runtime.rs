use crate::engine::net::Route;
use crate::engine::search::http::{self, Req, Resp};
use crate::engine::search::task::{guarded, throw_if_cancelled, CrawlError, CrawlResult, Signal};
use crate::engine::search::util::{
    js_string, json_num, now_ms, number_or_zero, sha1_hex, squash, str_or_empty, to_fixed,
    truthy_opt, Row,
};
use crate::engine::search::ReportFn;
use crate::engine::shared;
use crate::engine::Shared;
use futures::future::{BoxFuture, FutureExt, Shared as SharedFuture};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub fn watch_credentials(engine: &Shared, id: &'static str, reset: fn(&Shared)) {
    let weak = Arc::downgrade(engine);
    let mut changes = crate::engine::credentials::subscribe(engine);
    tokio::spawn(async move {
        loop {
            match changes.recv().await {
                Ok(changed) if changed != id => continue,
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    match weak.upgrade() {
                        Some(engine) => reset(&engine),
                        None => break,
                    }
                }
                Err(_) => break,
            }
        }
    });
}

pub const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";
const ACCEPT_LANGUAGE: &str = "en-US,en;q=0.8";
const MAX_CONTENT_LENGTH: usize = 32 * 1024 * 1024;

pub type Transport =
    Arc<dyn Fn(Req, Option<Signal>) -> BoxFuture<'static, CrawlResult<Resp>> + Send + Sync>;
pub type RowFilter = Arc<dyn Fn(Row) -> BoxFuture<'static, bool> + Send + Sync>;
pub type OnRows = Arc<dyn Fn(Vec<Row>) -> BoxFuture<'static, CrawlResult<()>> + Send + Sync>;

// Shared by every alias, segment and listing in an adapter run. A server
// stop cancels in-flight siblings without cancelling other providers.
#[derive(Default)]
pub struct RequestBudget {
    requests: AtomicU64,
    pub titles: Mutex<std::collections::HashSet<i64>>,
    halt: Signal,
}
impl RequestBudget {
    pub fn check(&self) -> CrawlResult<()> {
        self.halt.throw_if_aborted()
    }
    pub fn take(&self) -> CrawlResult<()> {
        self.halt.throw_if_aborted()?;
        if self.requests.fetch_add(1, Ordering::Relaxed) >= 32 {
            return Err(CrawlError::new(
                "Search request limit reached. Results may be incomplete.",
            )
            .code("TBOT_REQUEST_LIMIT"));
        }
        Ok(())
    }
    pub fn stop(&self, error: &CrawlError) {
        if crate::engine::search::scheduler::is_rate_limit_error(error)
            || matches!(error.status, Some(401 | 403))
            || error.code_is("TBOT_SOURCE_BLOCKED")
            || error.code_is("TBOT_REQUEST_LIMIT")
        {
            self.halt.abort(error.clone());
        }
    }
    pub async fn run<T>(&self, work: impl Future<Output = CrawlResult<T>>) -> CrawlResult<T> {
        self.take()?;
        let result = self.halt.race(work).await;
        if let Err(error) = &result {
            self.stop(error);
        }
        result
    }
}

#[derive(Clone, Default)]
pub struct AdapterOpts {
    pub budget: Arc<RequestBudget>,
    pub requested_year: Option<String>,
    pub request: Option<Transport>,
    pub cache: Option<bool>,
    pub signal: Option<Signal>,
    pub filter: Option<RowFilter>,
    pub on_rows: Option<OnRows>,
    pub report: Option<ReportFn>,
    pub defer_details: bool,
    pub identity: Option<Value>,
    pub category: String,
    pub bases: Option<Vec<String>>,
    pub title: Option<String>,
}

impl AdapterOpts {
    pub fn caching(&self) -> bool {
        self.cache != Some(false) && (self.request.is_none() || self.cache == Some(true))
    }
    pub fn catalog_caching(&self) -> bool {
        self.cache == Some(true) || self.request.is_none()
    }
    pub fn transport(&self, engine: &Shared, source: &str) -> Transport {
        let send = self
            .request
            .clone()
            .unwrap_or_else(|| default_transport(engine.clone(), source.to_string()));
        let budget = self.budget.clone();
        Arc::new(move |req, signal| {
            let (send, budget) = (send.clone(), budget.clone());
            async move {
                budget
                    .run(async move {
                        let response = send(req, signal).await?;
                        if matches!(response.status, 401 | 403 | 429)
                            || response.status == 503 && response.header("retry-after").is_some()
                        {
                            let mut error = CrawlError::new(format!("HTTP {}", response.status))
                                .status(response.status);
                            error.retry_after = response.header("retry-after");
                            error.has_response = true;
                            error.rate_limited = matches!(response.status, 429 | 503);
                            return Err(error);
                        }
                        Ok(response)
                    })
                    .await
            }
            .boxed()
        })
    }
    pub fn report(&self, value: Value) {
        if let Some(report) = &self.report {
            report(value);
        }
    }
    pub async fn filter(&self, row: &Row) -> bool {
        match &self.filter {
            Some(filter) => filter(row.clone()).await,
            None => true,
        }
    }
}

#[allow(clippy::result_large_err)]
pub async fn blocking<T: Send + 'static>(
    parse: impl FnOnce() -> CrawlResult<T> + Send + 'static,
) -> CrawlResult<T> {
    static PARSERS: Lazy<Arc<Semaphore>> = Lazy::new(|| Arc::new(Semaphore::new(3)));
    throw_if_cancelled()?;
    let permit = guarded(None, async {
        PARSERS
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| CrawlError::cancelled())
    })
    .await?;
    let signal = crate::engine::search::task::current_signal();
    let parsed = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if let Some(signal) = signal {
            signal.throw_if_aborted()?;
        }
        parse()
    })
    .await
    .map_err(|e| CrawlError::new(e.to_string()))??;
    throw_if_cancelled()?;
    Ok(parsed)
}

pub fn cancellation(signal: Option<&Signal>) -> CrawlResult<()> {
    throw_if_cancelled()?;
    match signal {
        Some(signal) => signal.throw_if_aborted(),
        None => Ok(()),
    }
}

pub fn now() -> i64 {
    now_ms()
}

static GLOBAL_GATE: Lazy<Arc<Semaphore>> = Lazy::new(|| Arc::new(Semaphore::new(24)));
static HOST_GATES: Lazy<Mutex<HashMap<String, Arc<Semaphore>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

async fn acquire(
    gate: Arc<Semaphore>,
    signal: Option<&Signal>,
) -> CrawlResult<OwnedSemaphorePermit> {
    guarded(signal, async move {
        gate.acquire_owned()
            .await
            .map_err(|_| CrawlError::new("Source gate closed"))
    })
    .await
}

fn host_limit(host: &str) -> usize {
    if host == "watchsomuch.to" {
        6
    } else {
        4
    }
}

fn host_gate(host: &str) -> Arc<Semaphore> {
    HOST_GATES
        .lock()
        .entry(host.to_string())
        .or_insert_with(|| Arc::new(Semaphore::new(host_limit(host))))
        .clone()
}

fn backup_after(
    source: &str,
    method: &reqwest::Method,
    route: Option<Route>,
    path: &str,
) -> Option<(std::time::Duration, Option<Route>)> {
    match source {
        "Torrentela" if method == reqwest::Method::GET => {
            Some((std::time::Duration::from_secs(5), None))
        }

        "WatchSoMuch"
            if method == reqwest::Method::GET
                && route == Some(Route::Direct)
                && path == "/Movies/ajTVTorrents.aspx" =>
        {
            Some((std::time::Duration::from_secs(2), Some(Route::Proxy)))
        }
        _ => None,
    }
}

fn retries_dropped_handshakes(source: &str) -> bool {
    source == "Torrentela"
}

fn deadline_ms(timeout_ms: u64) -> u64 {
    if timeout_ms == 0 {
        10_000
    } else {
        timeout_ms.clamp(1_000, 30_000)
    }
}

pub async fn request(
    engine: &Shared,
    source: &str,
    req: Req,
    signal: Option<&Signal>,
) -> CrawlResult<Resp> {
    request_with(engine, source, req, signal, false).await
}

pub async fn request_with(
    engine: &Shared,
    source: &str,
    mut req: Req,
    signal: Option<&Signal>,
    no_redirects: bool,
) -> CrawlResult<Resp> {
    throw_if_cancelled()?;
    let full = req.full_url();
    let parsed = url::Url::parse(&full)
        .map_err(|_| CrawlError::new(format!("Invalid URL: {full}")).code("ERR_INVALID_URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CrawlError::new("Source request must use HTTP or HTTPS"));
    }
    let host = parsed.host_str().unwrap_or("").to_string();

    let _host = acquire(host_gate(&host), signal).await?;
    let _global = acquire(GLOBAL_GATE.clone(), signal).await?;
    let timeout = deadline_ms(req.timeout_ms);
    if !req
        .headers
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("user-agent"))
    {
        req = req.header("User-Agent", USER_AGENT);
    }
    if !req
        .headers
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("accept-language"))
    {
        req = req.header("Accept-Language", ACCEPT_LANGUAGE);
    }
    if req.max_bytes.is_none() {
        req.max_bytes = Some(MAX_CONTENT_LENGTH);
    }

    req.timeout_ms = timeout + 5_000;
    let hedge = backup_after(
        source,
        &req.method,
        http::requested_route(engine, &req),
        parsed.path(),
    );
    let validate_tv_listing = source == "WatchSoMuch"
        && req.method == reqwest::Method::GET
        && parsed.path() == "/Movies/ajTVTorrents.aspx";
    let copy = |_: std::time::Duration, backup: bool| {
        let (mut req, parsed) = (req.clone(), &parsed);
        if let Some((_, Some(route))) = hedge.filter(|_| backup) {
            req.route = Some(route);
        }
        async move {
            let response = if !no_redirects {
                http::send_copy(engine, Some(source), req, signal, backup).await?
            } else {
                let client = engine
                    .net
                    .source_client_no_redirects(
                        parsed,
                        source,
                        http::requested_route(engine, &req),
                        backup,
                    )
                    .await
                    .map_err(CrawlError::new)?;
                let method = req.method.clone();
                http::logged(
                    engine,
                    Some(source),
                    parsed,
                    method.as_str(),
                    backup,
                    http::send_with(&client, req, parsed.clone(), signal),
                )
                .await?
            };

            if validate_tv_listing && (200..300).contains(&response.status) {
                return blocking(move || {
                    super::watchsomuch::validate_listing_body(&response.text()).map_err(
                        |mut error| {
                            error.code = Some("TBOT_INVALID_SOURCE_BODY".into());
                            error.status = Some(response.status);
                            error.has_response = true;
                            error.retry_after = response.header("retry-after");
                            error
                        },
                    )?;
                    Ok(response)
                })
                .await;
            }
            Ok(response)
        }
    };

    let deadline = std::time::Duration::from_millis(timeout);
    let send = |deadline| async move {
        match hedge {
            Some((after, None)) => http::hedged(after, deadline, copy).await,
            Some((after, Some(_))) => http::hedged_on_another_route(after, deadline, copy).await,
            None => copy(std::time::Duration::ZERO, false).await,
        }
    };
    let work = async {
        if retries_dropped_handshakes(source) {
            http::retry_dropped_handshake(deadline, signal, send).await
        } else {
            send(deadline).await
        }
    };
    match tokio::time::timeout(deadline, work).await {
        Ok(result) => result,
        Err(_) => {
            cancellation(signal)?;
            Err(CrawlError::new(format!(
                "{host} request timed out after {}s",
                crate::engine::search::util::number_string(timeout as f64 / 1000.0)
            ))
            .code("ETIMEDOUT"))
        }
    }
}

pub fn default_transport(engine: Shared, source: String) -> Transport {
    Arc::new(move |req, signal| {
        let engine = engine.clone();
        let source = source.clone();
        async move { request(&engine, &source, req, signal.as_ref()).await }.boxed()
    })
}

pub async fn race2<T>(
    a: Option<&Signal>,
    b: Option<&Signal>,
    work: impl Future<Output = CrawlResult<T>>,
) -> CrawlResult<T> {
    match (a, b) {
        (Some(a), Some(b)) => {
            a.throw_if_aborted()?;
            b.throw_if_aborted()?;
            tokio::select! {
                biased;
                _ = a.cancelled() => Err(a.reason()),
                _ = b.cancelled() => Err(b.reason()),
                result = work => result,
            }
        }
        (Some(s), None) | (None, Some(s)) => s.race(work).await,
        (None, None) => work.await,
    }
}

type Pending = SharedFuture<BoxFuture<'static, CrawlResult<Resp>>>;

struct SharedCall {
    future: Pending,
}

type SessionCalls = Mutex<HashMap<String, (u64, std::sync::Weak<SharedCall>)>>;

struct SessionCleanup {
    pending: std::sync::Weak<SessionCalls>,
    key: String,
    id: u64,
}

impl Drop for SessionCleanup {
    fn drop(&mut self) {
        if let Some(map) = self.pending.upgrade() {
            let mut map = map.lock();
            if map
                .get(&self.key)
                .is_some_and(|(stored, _)| *stored == self.id)
            {
                map.remove(&self.key);
            }
        }
    }
}

pub fn create_request_session(transport: Transport, signal: Option<Signal>) -> Transport {
    let pending: Arc<SessionCalls> = Arc::new(Mutex::new(HashMap::new()));
    let ids = Arc::new(AtomicU64::new(0));
    Arc::new(move |req: Req, call_signal: Option<Signal>| {
        if let Some(signal) = &signal {
            if let Err(error) = signal.throw_if_aborted() {
                return async move { Err(error) }.boxed();
            }
        }
        if let Some(call_signal) = &call_signal {
            if let Err(error) = call_signal.throw_if_aborted() {
                return async move { Err(error) }.boxed();
            }
        }

        let key = format!(
            "{:?}",
            (
                req.full_url(),
                req.method.as_str(),
                &req.body,
                &req.headers,
                req.accept_any_status,
                req.parse_json,
                req.timeout_ms,
                req.max_bytes,
                req.route
            )
        );
        let shared = {
            let mut map = pending.lock();
            if let Some(existing) = map.get(&key).and_then(|(_, weak)| weak.upgrade()) {
                existing
            } else {
                let id = ids.fetch_add(1, Ordering::Relaxed);
                let session_signal = signal.clone();
                let inner = transport.clone();
                let cleanup = SessionCleanup {
                    pending: Arc::downgrade(&pending),
                    key: key.clone(),
                    id,
                };

                let future: Pending = async move {
                    let _cleanup = cleanup;
                    race2(
                        session_signal.as_ref(),
                        None,
                        inner(req, session_signal.clone()),
                    )
                    .await
                }
                .boxed()
                .shared();
                let entry = Arc::new(SharedCall { future });
                map.insert(key, (id, Arc::downgrade(&entry)));
                entry
            }
        };
        async move {
            let call = shared.future.clone();
            let result = race2(call_signal.as_ref(), None, call).await;
            drop(shared);
            result
        }
        .boxed()
    })
}

pub async fn map_limit<I, T, F, Fut>(items: Vec<I>, limit: usize, f: F) -> CrawlResult<Vec<T>>
where
    F: Fn(I, usize) -> Fut,
    Fut: Future<Output = CrawlResult<T>>,
{
    let total = items.len();
    let queue: Mutex<VecDeque<(usize, I)>> = Mutex::new(items.into_iter().enumerate().collect());
    let output: Mutex<Vec<Option<T>>> = Mutex::new((0..total).map(|_| None).collect());
    let failure: Mutex<Option<CrawlError>> = Mutex::new(None);
    let workers = total.min(limit.max(1));
    let worker = || async {
        loop {
            if failure.lock().is_some() {
                break;
            }
            let next = queue.lock().pop_front();
            let Some((at, item)) = next else { break };
            let result = match throw_if_cancelled() {
                Ok(()) => f(item, at).await,
                Err(error) => Err(error),
            };
            match result {
                Ok(value) => output.lock()[at] = Some(value),
                Err(error) => {
                    failure.lock().get_or_insert(error);
                }
            }
        }
    };
    futures::future::join_all((0..workers).map(|_| worker())).await;
    if let Some(error) = failure.into_inner() {
        return Err(error);
    }
    Ok(output.into_inner().into_iter().flatten().collect())
}

pub fn info_hash(value: &str) -> String {
    crate::engine::search::crawl_utils::extract_plausible_magnet_hash(value)
        .filter(|hash| !hash.bytes().all(|b| b == hash.as_bytes()[0]))
        .unwrap_or_default()
}

pub fn parse_size(value: Option<&Value>) -> f64 {
    if let Some(Value::Number(n)) = value {
        let v = n.as_f64().unwrap_or(0.0);
        return if v.is_finite() { v.max(0.0) } else { 0.0 };
    }
    let text = str_or_empty(value).replace(',', "");
    let Some(m) = crate::re!(r"(?i)([0-9]+(?:\.[0-9]+)?)\s*([KMGTPE]?)(?:i?B|bytes?)?(?-u:\b)")
        .captures(&text)
    else {
        return 0.0;
    };
    let number: f64 = m[1].parse().unwrap_or(0.0);
    let unit = m[2].to_ascii_uppercase();
    let power = if unit.is_empty() {
        0
    } else {
        " KMGTPE".find(&unit).unwrap_or(0)
    };
    (number * 1024f64.powi(power as i32)).round()
}

pub fn first_truthy<'a>(row: &'a Row, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .filter_map(|k| row.get(*k))
        .find(|v| truthy_opt(Some(v)))
}

fn pending_reference(name: &str, magnet: &str) -> bool {
    match name {
        "WatchSoMuch" => super::watchsomuch::parse_pending(magnet).is_some(),
        "Torrentela" => super::torrentela::parse_pending(magnet).is_some(),
        _ => false,
    }
}

pub async fn normalize_row(row: &Row, source: Option<&str>) -> Option<Row> {
    let resource = shared::call(
        "resource-type.describe",
        json!([Value::Object(row.clone())]),
    )
    .await
    .ok()?;
    let explicit = source.filter(|s| !s.is_empty()).map(str::to_string);
    let size_value = first_truthy(row, &["size_bytes", "size", "size_text"]);
    if resource.get("kind").and_then(Value::as_str) == Some("cloud") {
        let title = squash(&str_or_empty(first_truthy(row, &["title", "name"])));
        if title.is_empty() {
            return None;
        }
        let url = js_string(resource.get("url"));
        let mut meta = shared::call(
            "resource-type.metadata",
            json!([Value::Object(row.clone())]),
        )
        .await
        .ok()?
        .as_object()
        .cloned()
        .unwrap_or_default();
        meta.insert("kind".into(), json!("cloud"));
        let mut out = row.clone();
        out.insert("title".into(), json!(title));
        set_source(&mut out, explicit.as_deref(), row);

        out.insert("magnet_link".into(), json!(url));
        out.insert("info_hash".into(), json!(sha1_hex(&format!("cloud:{url}"))));
        out.insert(
            "resource_meta".into(),
            json!(Value::Object(meta).to_string()),
        );
        out.insert("size_bytes".into(), json_num(parse_size(size_value)));
        out.insert("seeders".into(), json!(0));
        out.insert("leechers".into(), json!(0));
        return Some(out);
    }
    let magnet = str_or_empty(first_truthy(row, &["magnet_link", "magnet"]));
    let name = explicit
        .clone()
        .unwrap_or_else(|| str_or_empty(row.get("source")));
    let pending = pending_reference(&name, &magnet);

    let direct = magnet
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("magnet:"));
    let hash = if pending {
        sha1_hex(&magnet)
    } else {
        let own = info_hash(&str_or_empty(first_truthy(row, &["info_hash", "hash"])));
        if direct {
            let linked = info_hash(&magnet);
            if !own.is_empty() && linked != own {
                return None;
            }
            linked
        } else if own.is_empty() {
            info_hash(&magnet)
        } else {
            own
        }
    };
    let title = squash(&str_or_empty(first_truthy(row, &["title", "name"])));
    if magnet.starts_with("pending:") && !pending {
        return None;
    }
    if hash.is_empty() || title.is_empty() {
        return None;
    }
    let size = parse_size(size_value);
    let link = if pending || direct {
        magnet
    } else {
        format!(
            "magnet:?xt=urn:btih:{hash}&dn={}",
            crate::engine::search::util::encode_uri_component(&title)
        )
    };
    let tv = is_tv_title(&title);
    let mut out = row.clone();
    out.insert("title".into(), json!(title));
    out.insert("info_hash".into(), json!(hash));
    set_source(&mut out, explicit.as_deref(), row);
    out.insert("magnet_link".into(), json!(link));
    out.insert("size_bytes".into(), json_num(size));
    let size_text = match row.get("size_text") {
        Some(v) if truthy_opt(Some(v)) => v.clone(),
        _ => json!(if size > 0.0 {
            format!("{} GB", to_fixed(size / 1073741824.0, 2))
        } else {
            String::new()
        }),
    };
    out.insert("size_text".into(), size_text);
    out.insert(
        "seeders".into(),
        json_num(number_or_zero(row.get("seeders")).max(0.0)),
    );
    out.insert(
        "leechers".into(),
        json_num(number_or_zero(row.get("leechers")).max(0.0)),
    );
    let category = match row.get("category") {
        Some(v) if truthy_opt(Some(v)) => v.clone(),
        _ => json!(if tv { "TV Shows" } else { "Movies" }),
    };
    out.insert("category".into(), category);
    let published = match row.get("published_date") {
        Some(v) if truthy_opt(Some(v)) => v.clone(),
        _ => Value::Null,
    };
    out.insert("published_date".into(), published);
    Some(out)
}

pub fn is_tv_title(title: &str) -> bool {
    crate::re!(r"(?i)(?-u:\b)S[0-9]{1,2}(?:E[0-9]+)?(?-u:\b)|(?-u:\b)seasons?\s+[0-9]+")
        .is_match(title)
}

fn set_source(out: &mut Row, explicit: Option<&str>, row: &Row) {
    match explicit {
        Some(s) => {
            out.insert("source".into(), json!(s));
        }
        None => {
            if let Some(v) = row.get("source") {
                out.insert("source".into(), v.clone());
            }
        }
    }
}

pub async fn dedupe_rows(rows: Vec<Row>) -> Vec<Row> {
    let mut found: Vec<Row> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for raw in rows {
        let Some(row) = normalize_row(&raw, None).await else {
            continue;
        };
        let hash = js_string(row.get("info_hash"));
        match index.get(&hash) {
            Some(&at) => {
                let old = found[at].clone();
                let mut merged = old.clone();
                let pick = |key: &str| -> Value {
                    match old.get(key) {
                        Some(v) if truthy_opt(Some(v)) => v.clone(),
                        _ => row.get(key).cloned().unwrap_or(Value::Null),
                    }
                };
                merged.insert("size_bytes".into(), pick("size_bytes"));
                merged.insert("size_text".into(), pick("size_text"));
                let meta = shared::call(
                    "result-activity.mergeMeta",
                    json!([
                        old.get("resource_meta").cloned().unwrap_or(Value::Null),
                        row.get("resource_meta").cloned().unwrap_or(Value::Null)
                    ]),
                )
                .await
                .unwrap_or(Value::Null);
                if meta.is_null() {
                    merged.remove("resource_meta");
                } else {
                    merged.insert("resource_meta".into(), meta);
                }
                let max = |key: &str| {
                    json_num(number_or_zero(old.get(key)).max(number_or_zero(row.get(key))))
                };
                merged.insert("seeders".into(), max("seeders"));
                merged.insert("leechers".into(), max("leechers"));
                found[at] = merged;
            }
            None => {
                index.insert(hash, found.len());
                found.push(row);
            }
        }
    }
    found
}

pub fn is_challenge(html: &str) -> bool {
    crate::re!(r#"(?i)<title>\s*(?:Just a moment|Attention Required|Access Denied)|id=["']challenge-form|cf-chl-|captcha-container|verify (?:that )?you are human|Checking your browser|DDoS-Guard"#)
        .is_match(html)
}

pub fn spread(a: &Row, b: &Row) -> Row {
    let mut out = a.clone();
    for (k, v) in b {
        out.insert(k.clone(), v.clone());
    }
    out
}

pub fn row_of(value: Value) -> Row {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}
