use crate::engine::search::http::{self, Req, Resp};
use crate::engine::search::task::{guarded, throw_if_cancelled, CrawlError, CrawlResult, Signal};
use crate::engine::search::util::{
    iso, js_string, json_num, now_ms, number_or_zero, parse_date, sha1_hex, squash, str_or_empty,
    to_fixed, truthy_opt, Row,
};
use crate::engine::search::ReportFn;
use crate::engine::shared;
use crate::engine::Shared;
use futures::future::{BoxFuture, FutureExt};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub(super) fn attach_activity(row: &mut Row, source: &str, seeds: Value, peers: Value) {
    if let Ok(meta @ Value::String(_)) =
        shared::call_blocking("result-activity.sourceMeta", json!([source, seeds, peers]))
    {
        row.insert("resource_meta".into(), meta);
    }
}

pub(super) fn publication_date(value: Option<&Value>) -> Option<String> {
    let ms = match value? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => parse_date(s),
        _ => None,
    }?;
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .filter(|d| d.timestamp() > 0)
        .map(|_| iso(ms))
}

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
    pub signal: Option<Signal>,
    pub filter: Option<RowFilter>,
    pub on_rows: Option<OnRows>,
    pub report: Option<ReportFn>,
    pub identity: Option<Value>,
    pub category: String,
}

impl AdapterOpts {
    pub fn transport(&self, engine: &Shared, source: &'static str) -> Transport {
        let engine = engine.clone();
        let budget = self.budget.clone();
        Arc::new(move |req, signal| {
            let (engine, budget) = (engine.clone(), budget.clone());
            async move {
                budget
                    .run(async move {
                        let response = request(&engine, source, req, signal.as_ref()).await?;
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
    mut req: Req,
    signal: Option<&Signal>,
) -> CrawlResult<Resp> {
    throw_if_cancelled()?;
    let parsed = req.parsed_url()?;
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
    let torrentela = source == "Torrentela";
    let hedge = torrentela && req.method == reqwest::Method::GET;
    let validate_tv_listing = source == "WatchSoMuch"
        && req.method == reqwest::Method::GET
        && parsed.path() == "/Movies/ajTVTorrents.aspx";
    let copy = |_: std::time::Duration, backup: bool| {
        let (req, parsed) = (req.clone(), &parsed);
        async move {
            let response = http::send_parsed(engine, source, req, parsed, signal, backup).await?;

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
        if hedge {
            http::hedged(std::time::Duration::from_secs(5), deadline, copy).await
        } else {
            copy(deadline, false).await
        }
    };
    let work = async {
        if torrentela {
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

pub async fn normalize_row(row: &Row, source: &str) -> Option<Row> {
    let resource = shared::call(
        "resource-type.describe",
        json!([Value::Object(row.clone())]),
    )
    .await
    .ok()?;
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
        out.insert("source".into(), json!(source));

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
    let pending = pending_reference(source, &magnet);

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
    out.insert("source".into(), json!(source));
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

// Callers have already normalized each row and validated its hash. Preserve
// first-seen order, merging activity and missing sizes across result pages.
pub async fn dedupe_rows(rows: Vec<Row>) -> Vec<Row> {
    let mut found = indexmap::IndexMap::<String, Row>::new();
    for row in rows {
        let hash = js_string(row.get("info_hash"));
        let Some(old) = found.get_mut(&hash) else {
            found.insert(hash, row);
            continue;
        };
        for key in ["size_bytes", "size_text"] {
            if !truthy_opt(old.get(key)) {
                old.insert(key.into(), row.get(key).cloned().unwrap_or(Value::Null));
            }
        }
        let meta = shared::call(
            "result-activity.mergeMeta",
            json!([old.get("resource_meta"), row.get("resource_meta")]),
        )
        .await
        .unwrap_or(Value::Null);
        if meta.is_null() {
            old.remove("resource_meta");
        } else {
            old.insert("resource_meta".into(), meta);
        }
        for key in ["seeders", "leechers"] {
            let n = number_or_zero(old.get(key)).max(number_or_zero(row.get(key)));
            old.insert(key.into(), json_num(n));
        }
    }
    found.into_values().collect()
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
