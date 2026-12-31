use super::runtime::{
    self, cancellation, create_request_session, is_challenge, map_limit, normalize_row, now,
    spread, AdapterOpts, Transport,
};
use crate::engine::search::http::{Req, Resp};
use crate::engine::search::task::{CrawlError, CrawlResult, Signal};
use crate::engine::search::util::{js_string, squash, Row};
use crate::engine::search::Log;
use futures::future::BoxFuture;
use indexmap::{IndexMap, IndexSet};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use scraper::{ElementRef, Html, Selector};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub const DETAIL_TTL: i64 = 15 * 60 * 1000;
pub const TTL: i64 = 15 * 60 * 1000;

pub fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("valid selector")
}

pub fn text_of(el: &ElementRef) -> String {
    el.text().collect()
}

pub fn clean(value: &str) -> String {
    squash(value)
}

pub fn count(value: &str) -> i64 {
    let digits: String = clean(value)
        .chars()
        .filter(|c| c.is_ascii_digit())
        .collect();
    digits
        .parse::<f64>()
        .map(|n| n.max(0.0) as i64)
        .unwrap_or(0)
}

pub fn category(title: &str, label: &str) -> &'static str {
    if crate::re!(r"(?i)(?-u:\b)(?:tv|television|episode|season|anime)(?-u:\b)").is_match(label) {
        return "TV Shows";
    }
    if crate::re!(r"(?i)(?-u:\b)movies?(?-u:\b)").is_match(label) {
        return "Movies";
    }
    if runtime::is_tv_title(title) {
        "TV Shows"
    } else {
        "Movies"
    }
}

static DETAIL_IDENTITIES: Lazy<Mutex<IndexMap<String, (Row, i64)>>> =
    Lazy::new(|| Mutex::new(IndexMap::new()));

pub fn cached_detail_identity(source: &str, url: &str, opts: &AdapterOpts) -> Option<Row> {
    if !opts.caching() {
        return None;
    }
    let key = format!("{source}:{url}");
    let mut cache = DETAIL_IDENTITIES.lock();
    match cache.get(&key) {
        Some((data, expires)) if *expires > now() => Some(data.clone()),
        Some(_) => {
            cache.shift_remove(&key);
            None
        }
        None => None,
    }
}

pub async fn resolve_detail_identity(
    source: &str,
    url: &str,
    get: &HtmlGet,
    opts: &AdapterOpts,
) -> CrawlResult<Row> {
    cancellation(opts.signal.as_ref())?;
    if let Some(cached) = cached_detail_identity(source, url, opts) {
        return Ok(cached);
    }
    let data = magnet_from(&get.get(url).await?);
    cancellation(opts.signal.as_ref())?;
    let hash = data
        .as_ref()
        .map(|d| {
            runtime::info_hash(&crate::engine::search::util::str_or_empty(
                runtime::first_truthy(d, &["info_hash", "magnet_link"]),
            ))
        })
        .unwrap_or_default();
    if hash.is_empty() {
        return Err(CrawlError::new("detail page has no valid torrent hash"));
    }
    let mut identity = Map::new();
    identity.insert("info_hash".into(), json!(hash));
    if let Some(link) = data.as_ref().and_then(|d| d.get("magnet_link")) {
        identity.insert("magnet_link".into(), link.clone());
    }
    if opts.caching() {
        let mut cache = DETAIL_IDENTITIES.lock();
        cache.insert(
            format!("{source}:{url}"),
            (identity.clone(), now() + DETAIL_TTL),
        );
        while cache.len() > 8192 {
            cache.shift_remove_index(0);
        }
    }
    Ok(identity)
}

static MAGNET_LINKS: Lazy<Selector> = Lazy::new(|| selector(r#"a[href^="magnet:"]"#));
static HASH_FIELDS: Lazy<Selector> = Lazy::new(|| {
    selector(r#"[data-infohash], [data-info-hash], input[name="infohash"], input#infohash"#)
});
static LINKS: Lazy<Selector> = Lazy::new(|| selector("a[href]"));

fn val(el: &ElementRef) -> Option<String> {
    if el.value().name() == "textarea" {
        return Some(text_of(el));
    }
    el.value().attr("value").map(str::to_string)
}

pub fn magnet_from(html: &str) -> Option<Row> {
    let doc = Html::parse_document(html);
    for el in doc.select(&MAGNET_LINKS) {
        let magnet = el.value().attr("href").unwrap_or("");
        let hash = runtime::info_hash(magnet);
        if !hash.is_empty() {
            return Some(runtime::row_of(
                json!({ "info_hash": hash, "magnet_link": magnet }),
            ));
        }
    }

    let known = doc.select(&HASH_FIELDS).next().and_then(|field| {
        let v = field.value();
        [v.attr("data-infohash"), v.attr("data-info-hash")]
            .into_iter()
            .flatten()
            .find(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| val(&field))
    });
    let mut hash = runtime::info_hash(&known.unwrap_or_default());
    if hash.is_empty() {
        let link = doc
            .select(&LINKS)
            .filter_map(|el| el.value().attr("href"))
            .find(|href| {
                crate::re!(r"(?i)/(?:torrent/)?[a-f0-9]{40}\.torrent(?:\?|$)").is_match(href)
            });
        if let Some(link) = link {
            if let Some(m) = crate::re!(r"(?i)([a-f0-9]{40})\.torrent").captures(link) {
                hash = runtime::info_hash(&m[1]);
            }
        }
    }
    if hash.is_empty() {
        None
    } else {
        Some(runtime::row_of(json!({ "info_hash": hash })))
    }
}

pub fn linked_pages(
    doc: &Html,
    current_url: &str,
    accepts: impl Fn(&url::Url, &ElementRef) -> bool,
) -> Vec<String> {
    let Ok(current) = url::Url::parse(current_url) else {
        return Vec::new();
    };
    let mut links = IndexSet::new();
    for el in doc.select(&LINKS) {
        let href = el.value().attr("href").unwrap_or("");
        let Ok(mut url) = current.join(href) else {
            continue;
        };
        if url.origin() != current.origin()
            || url.as_str() == current.as_str()
            || !accepts(&url, &el)
        {
            continue;
        }
        url.set_fragment(None);
        links.insert(url.to_string());
    }
    links.into_iter().collect()
}

pub fn same_search(left: &url::Url, right: &url::Url, page_keys: &[&str]) -> bool {
    let entries = |url: &url::Url| {
        let mut pairs: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(k, _)| !page_keys.contains(&k.as_ref()))
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        pairs.sort();
        pairs
    };
    entries(left) == entries(right)
}

pub struct HtmlGet {
    budget: Arc<runtime::RequestBudget>,
    torrentela: bool,
    send: Transport,
    cookies: Mutex<HashMap<String, IndexMap<String, String>>>,
    timeout: u64,
    signal: Option<crate::engine::search::task::Signal>,
}

impl HtmlGet {
    pub fn new(engine: &crate::engine::Shared, source: &str, opts: &AdapterOpts) -> HtmlGet {
        HtmlGet {
            torrentela: source == "Torrentela",
            budget: opts.budget.clone(),
            send: create_request_session(opts.transport(engine, source), opts.signal.clone()),
            cookies: Mutex::new(HashMap::new()),
            timeout: 10_000,
            signal: opts.signal.clone(),
        }
    }

    pub async fn raw(&self, url: &str, headers: Vec<(String, String)>) -> CrawlResult<Resp> {
        cancellation(self.signal.as_ref())?;
        let origin = url::Url::parse(url)
            .map(|u| u.origin().ascii_serialization())
            .map_err(|_| CrawlError::new(format!("Invalid URL: {url}")))?;
        let mut req = Req::get(url)
            .text()
            .any_status()
            .timeout(self.timeout)
            .header("Accept", "text/html,application/xhtml+xml");
        let jar = self
            .cookies
            .lock()
            .get(&origin)
            .filter(|jar| !jar.is_empty())
            .map(|jar| {
                jar.iter()
                    .map(|(name, value)| format!("{name}={value}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            });
        if let Some(cookie) = jar {
            req = req.header("Cookie", cookie);
        }
        req = req.headers(headers);
        let response = (self.send)(req, self.signal.clone()).await?;
        cancellation(self.signal.as_ref())?;
        let html = response.text();
        if is_challenge(&html) {
            return Err(CrawlError::new("blocked by an anti-bot challenge"));
        }
        if response.status >= 400 {
            let message = maintenance_notice(response.status, &html, chrono::Utc::now())
                .unwrap_or_else(|| format!("HTTP {}", response.status));
            return Err(http_status_error(&response, message));
        }
        let set_cookies = response.set_cookies();

        let cookie_origin = if response.url.is_empty() {
            Some(origin)
        } else {
            url::Url::parse(&response.url)
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https"))
                .map(|url| url.origin().ascii_serialization())
        };
        if let Some(origin) = cookie_origin.filter(|_| !set_cookies.is_empty()) {
            let mut cookies = self.cookies.lock();
            let jar = cookies.entry(origin).or_default();
            for set_cookie in set_cookies {
                if let Some(m) =
                    crate::re!(r"^([!#$%&'*+.^_`|~\w-]+)=([^;\r\n]*)").captures(&set_cookie)
                {
                    if crate::re!(r"(?i);\s*max-age=0(?:;|$)").is_match(&set_cookie) {
                        jar.shift_remove(&m[1]);
                    } else {
                        jar.insert(m[1].to_string(), m[2].to_string());
                    }
                }
            }
        }
        Ok(response)
    }

    pub async fn get(&self, url: &str) -> CrawlResult<String> {
        let html = if self.torrentela && crate::web::uses_session("Torrentela") {
            cancellation(self.signal.as_ref())?;
            let html = crate::engine::search::task::guarded(self.signal.as_ref(), async {
                self.budget.run(crate::web::torrentela_page(url)).await
            })
            .await?;
            cancellation(self.signal.as_ref())?;
            if super::runtime::is_challenge(&html) {
                return Err(
                    CrawlError::new("Site verification challenge").code("TBOT_SOURCE_BLOCKED")
                );
            }
            html
        } else {
            self.raw(url, Vec::new()).await?.text()
        };
        if html.trim().is_empty() {
            return Err(CrawlError::new("empty or non-HTML response"));
        }
        Ok(html)
    }
}

pub(crate) fn maintenance_notice(
    status: u16,
    html: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<String> {
    if status != 503
        || !crate::re!(r"(?i)maintenance|mantenimiento|volvemos pronto|be back").is_match(html)
    {
        return None;
    }
    let back = crate::re!(
        r"Date\.UTC\(\s*(\d{4})\s*,\s*(\d{1,2})\s*,\s*(\d{1,2})\s*,\s*(\d{1,2})\s*,\s*(\d{1,2})"
    )
    .captures(html)
    .and_then(|c| {
        let n = |i: usize| c[i].parse::<u32>().ok();

        let utc = chrono::NaiveDate::from_ymd_opt(c[1].parse().ok()?, n(2)? + 1, n(3)?)?
            .and_hms_opt(n(4)?, n(5)?, 0)?
            .and_utc();
        let ahead = utc - now;
        if ahead <= chrono::TimeDelta::zero() || ahead > chrono::TimeDelta::hours(48) {
            return None;
        }
        let local = utc.with_timezone(&chrono::Local);
        let today = now.with_timezone(&chrono::Local).date_naive() == local.date_naive();
        Some(
            local
                .format(if today { "%H:%M" } else { "%-d %b %H:%M" })
                .to_string(),
        )
    });
    Some(match back {
        Some(time) => format!("server down for maintenance (back around {time})"),
        None => "server down for maintenance".into(),
    })
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    pub items: Vec<Row>,
    pub next: Vec<String>,
    pub expansions: Vec<Expansion>,
    pub listing_limit: Option<String>,
    pub large_page_confirmed: bool,
}

#[derive(Clone, Debug)]
pub struct Expansion {
    pub url: String,
    pub capacity: i64,
    pub source_count: usize,
}

pub type FirstPage = Arc<
    dyn for<'a> Fn(
            String,
            String,
            &'a AdapterOpts,
            &'a HtmlGet,
        ) -> BoxFuture<'a, CrawlResult<(String, Page)>>
        + Send
        + Sync,
>;
pub type ParsePage =
    Arc<dyn Fn(String, String) -> BoxFuture<'static, CrawlResult<Page>> + Send + Sync>;

pub struct HtmlConfig {
    pub name: &'static str,
    pub bases: Vec<String>,
    pub cache_detail_identity: bool,
    pub pending_link: Option<fn(&str) -> CrawlResult<String>>,
    pub first_page: FirstPage,
    pub parse_page: ParsePage,
}

fn http_status_error(response: &Resp, message: impl Into<String>) -> CrawlError {
    let mut err = CrawlError::new(message).status(response.status);
    err.has_response = true;
    err.retry_after = response.header("retry-after");
    if response.status == 429 {
        err = err.rate_limited();
    }
    err
}

pub(super) fn wrap_source_error(message: String, cause: Option<&CrawlError>) -> CrawlError {
    match cause {
        Some(err) => CrawlError {
            message,
            ..err.clone()
        },
        None => CrawlError::new(message),
    }
}

#[derive(Default)]
struct CrawlState {
    pages_fetched: i64,
    partial: bool,
    reason: String,
    listing_limit: Option<String>,
    failed_requests: i64,
    deferred_details: Option<i64>,
    reasons: IndexSet<String>,
    rate_limit_error: Option<CrawlError>,
}

impl CrawlState {
    fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("pagesFetched".into(), json!(self.pages_fetched));
        out.insert("partial".into(), json!(self.partial));
        out.insert("reason".into(), json!(self.reason));
        out.insert(
            "listingLimit".into(),
            self.listing_limit
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        out.insert("failedRequests".into(), json!(self.failed_requests));
        if let Some(n) = self.deferred_details {
            out.insert("deferredDetails".into(), json!(n));
        }
        Value::Object(out)
    }
    fn note_error(&mut self, err: &CrawlError) {
        if self.rate_limit_error.is_none()
            && crate::engine::search::scheduler::is_rate_limit_error(err)
        {
            self.rate_limit_error = Some(err.clone());
        }
    }
    fn fail(&mut self, message: String, request_failed: bool) {
        self.partial = true;
        if request_failed {
            self.failed_requests += 1;
        }
        self.note(message);
    }
    fn note(&mut self, message: String) {
        self.reasons.insert(message);
        self.reason = self.reasons.iter().cloned().collect::<Vec<_>>().join("; ");
    }
}

struct QueuedPage {
    url: String,
    expansion: Option<Expansion>,
}

pub async fn crawl_html(
    engine: &crate::engine::Shared,
    config: &HtmlConfig,
    keyword: &str,
    log: &Log,
    opts: &AdapterOpts,
) -> CrawlResult<Vec<Row>> {
    let query = clean(keyword);
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let get = HtmlGet::new(engine, config.name, opts);
    let bases = opts.bases.clone().unwrap_or_else(|| config.bases.clone());
    let state = Mutex::new(CrawlState::default());
    let report = || opts.report(state.lock().to_json());
    let mut first: Option<(String, Page, String)> = None;
    let mut last_error: Option<CrawlError> = None;
    let mut rate_limit_error: Option<CrawlError> = None;
    for candidate in &bases {
        cancellation(opts.signal.as_ref())?;
        match (config.first_page)(candidate.clone(), query.clone(), opts, &get).await {
            Ok((url, page)) => {
                first = Some((url, page, candidate.clone()));
                break;
            }
            Err(err) => {
                cancellation(opts.signal.as_ref())?;
                log(&format!("{}: {candidate}: {}", config.name, err.message));
                if rate_limit_error.is_none()
                    && crate::engine::search::scheduler::is_rate_limit_error(&err)
                {
                    rate_limit_error = Some(err.clone());
                }
                let stop = super::additional::stops_alias_loop(&err);
                last_error = Some(err);
                if stop {
                    break;
                }
            }
        }
    }
    let Some((first_url, first_page, base)) = first else {
        let reason = format!(
            "{} unavailable: {}",
            config.name,
            last_error
                .as_ref()
                .map(|e| e.message.as_str())
                .filter(|m| !m.is_empty())
                .unwrap_or("no verified endpoint")
        );
        {
            let mut s = state.lock();
            s.partial = true;
            s.reason = reason.clone();
        }
        report();
        let cause = rate_limit_error.as_ref().or(last_error.as_ref());
        return Err(wrap_source_error(reason, cause));
    };
    let base_url =
        url::Url::parse(&base).map_err(|_| CrawlError::new(format!("Invalid URL: {base}")))?;
    let all_rows: Mutex<Vec<Row>> = Mutex::new(Vec::new());
    let seen_items: Mutex<HashSet<String>> = Mutex::new(HashSet::new());
    let mut seen_pages: HashSet<String> = HashSet::from([first_url.clone()]);
    let mut fingerprints: HashSet<String> = HashSet::new();
    let mut queue: Vec<QueuedPage> = Vec::new();
    let detail_limit = 4;

    macro_rules! consume {
        ($page:expr, $expansion:expr) => {{
            let page: Page = $page;
            let expansion: Option<Expansion> = $expansion;

            cancellation(opts.signal.as_ref())?;
            state.lock().pages_fetched += 1;
            let mut keys: Vec<String> = page
                .items
                .iter()
                .map(|item| crate::engine::search::util::str_or_empty(runtime::first_truthy(item, &["href", "info_hash", "magnet_link", "title"])))
                .collect();
            keys.sort();
            let fingerprint = keys.join("|");
            let repeated = !fingerprint.is_empty() && fingerprints.contains(&fingerprint);
            if repeated && expansion.is_none() {
                state.lock().fail("source repeated a search page; remaining coverage could not be verified".into(), false);
                report();
            } else {
                if !fingerprint.is_empty() {
                    fingerprints.insert(fingerprint);
                }
                for next in &page.next {
                    if seen_pages.insert(next.clone()) {
                        queue.push(QueuedPage { url: next.clone(), expansion: None });
                    }
                }
                for more in &page.expansions {
                    if seen_pages.insert(more.url.clone()) {
                        queue.push(QueuedPage { url: more.url.clone(), expansion: Some(more.clone()) });
                    }
                }

                if let Some(expansion) = &expansion {
                    if repeated && expansion.source_count as i64 >= expansion.capacity && page.next.is_empty() {
                        state.lock().fail("Increasing the result limit returned the same full page; the site may have ignored the larger limit".into(), false);
                    }
                }
                if let Some(limit) = &page.listing_limit {
                    let mut s = state.lock();
                    s.listing_limit = Some(limit.clone());
                    s.fail(limit.clone(),false);
                }
                let mut candidates = Vec::new();
                for item in page.items {
                    let key = crate::engine::search::util::str_or_empty(runtime::first_truthy(&item, &["info_hash", "magnet_link", "href", "title"]));
                    if key.is_empty() || !seen_items.lock().insert(key) {
                        continue;
                    }
                    if item.get("category").and_then(Value::as_str) == Some("Other") {
                        continue;
                    }
                    candidates.push(item);
                }

                let filter_workers = 4;

                let relevant = map_limit(candidates, filter_workers, |item, _| async move {
                    let mut probe = item.clone();
                    probe.insert("source".into(), json!(config.name));
                    Ok::<_, CrawlError>(opts.filter(&probe).await.then_some(item))
                }).await?.into_iter().flatten().collect();
                let resolved = map_limit(relevant, detail_limit, |item, _| resolve_item(config, &get, &base_url, &state, opts, item)).await?;
                let rows = runtime::dedupe_rows(resolved.into_iter().flatten().collect()).await;
                all_rows.lock().extend(rows.iter().cloned());
                if !rows.is_empty() {
                    if let Some(on_rows) = &opts.on_rows {
                        on_rows(rows).await?;
                    }
                }
                report();
            }
        }};
    }

    consume!(first_page, None);
    opts.budget.check()?;
    while !queue.is_empty() {
        cancellation(opts.signal.as_ref())?;
        let stop = state.lock().rate_limit_error.clone();
        if let Some(err) = stop {
            report();
            return Err(err);
        }
        let take = queue.len().min(3);
        let chunk: Vec<QueuedPage> = queue.drain(..take).collect();

        let fetched = map_limit(chunk, 3, |task, _| {
            let get = &get;
            let state = &state;
            async move {
                let result = match get.get(&task.url).await {
                    Ok(html) => (config.parse_page)(html, task.url.clone()).await,
                    Err(e) => Err(e),
                };
                match result {
                    Ok(page) => Ok(Some((page, task.expansion))),
                    Err(err) => {
                        cancellation(opts.signal.as_ref())?;
                        opts.budget.stop(&err);
                        let mut s = state.lock();
                        if super::additional::stops_alias_loop(&err) {
                            s.rate_limit_error = Some(err.clone());
                        }
                        s.note_error(&err);
                        s.fail(format!("search page unavailable ({})", err.message), true);
                        Ok(None)
                    }
                }
            }
        })
        .await?;
        for (page, expansion) in fetched.into_iter().flatten() {
            consume!(page, expansion);
        }
    }
    report();
    let rows = runtime::dedupe_rows(all_rows.into_inner()).await;
    let s = state.into_inner();
    if let Some(err) = s.rate_limit_error {
        return Err(err);
    }
    if rows.is_empty() && s.failed_requests > 0 {
        return Err(wrap_source_error(
            format!("{}: {}", config.name, s.reason),
            None,
        ));
    }
    log(&format!(
        "{}: {} unique releases across {} pages{}.",
        config.name,
        rows.len(),
        s.pages_fetched,
        if s.partial { " (partial)" } else { "" }
    ));
    Ok(rows)
}

async fn resolve_item(
    config: &HtmlConfig,
    get: &HtmlGet,
    base: &url::Url,
    state: &Mutex<CrawlState>,
    opts: &AdapterOpts,
    item: Row,
) -> CrawlResult<Option<Row>> {
    cancellation(opts.signal.as_ref())?;
    let attempt: CrawlResult<Option<Row>> = async {
        let mut row = normalize_row(&item, Some(config.name)).await;
        let href = crate::engine::search::util::str_or_empty(item.get("href"));
        if row.is_none() && !href.is_empty() {
            let detail = base
                .join(&href)
                .map_err(|_| CrawlError::new(format!("Invalid URL: {href}")))?;
            if detail.origin() != base.origin() {
                return Err(CrawlError::new("detail link changed to an unverified host"));
            }
            let detail_url = detail.to_string();

            let mut data = if config.cache_detail_identity {
                cached_detail_identity(config.name, &detail_url, opts)
            } else {
                None
            };
            if data.is_none() && opts.defer_details {
                if let Some(pending_link) = config.pending_link {
                    let link = pending_link(detail.path())?;
                    {
                        let mut s = state.lock();
                        s.deferred_details = Some(s.deferred_details.unwrap_or(0) + 1);
                    }
                    let mut pending = item.clone();
                    pending.insert("magnet_link".into(), json!(link));
                    return Ok(normalize_row(&pending, Some(config.name)).await);
                }
            }
            if data.is_none() {
                data = if config.cache_detail_identity {
                    Some(resolve_detail_identity(config.name, &detail_url, get, opts).await?)
                } else {
                    magnet_from(&get.get(&detail_url).await?)
                };
            }
            let Some(data) = data else {
                return Err(CrawlError::new("detail page has no valid torrent hash"));
            };
            row = normalize_row(&spread(&item, &data), Some(config.name)).await;
        }
        let Some(row) = row else {
            return Err(CrawlError::new("no valid torrent hash"));
        };
        if row.get("category").and_then(Value::as_str) == Some("Other") || !opts.filter(&row).await
        {
            return Ok(None);
        }
        Ok(Some(row))
    }
    .await;
    match attempt {
        Ok(row) => Ok(row),
        Err(err) => {
            cancellation(opts.signal.as_ref())?;
            let mut s = state.lock();
            s.note_error(&err);
            s.fail(
                format!(
                    "some release details could not be fetched ({})",
                    err.message
                ),
                true,
            );
            Ok(None)
        }
    }
}

static HASH_CACHE: Lazy<Mutex<IndexMap<String, (Row, i64)>>> =
    Lazy::new(|| Mutex::new(IndexMap::new()));

pub struct Context {
    pub source: &'static str,
    pub log: Log,
    pub opts: AdapterOpts,
    transport: Transport,
    pub rows: Mutex<IndexMap<String, Row>>,
    pub stats: Mutex<Map<String, Value>>,
    reasons: Mutex<IndexSet<String>>,
}

impl Context {
    pub fn new(
        engine: &crate::engine::Shared,
        source: &'static str,
        log: &Log,
        opts: &AdapterOpts,
    ) -> Context {
        let mut stats = Map::new();
        stats.insert("pagesFetched".into(), json!(0));
        stats.insert("partial".into(), json!(false));
        Context {
            source,
            log: log.clone(),
            opts: opts.clone(),
            transport: opts.transport(engine, source),
            rows: Mutex::new(IndexMap::new()),
            stats: Mutex::new(stats),
            reasons: Mutex::new(IndexSet::new()),
        }
    }

    pub fn partial(&self, reason: &str) {
        let joined = {
            let mut reasons = self.reasons.lock();
            reasons.insert(reason.to_string());
            reasons.iter().cloned().collect::<Vec<_>>().join("; ")
        };
        {
            let mut stats = self.stats.lock();
            stats.insert("partial".into(), json!(true));
            stats.insert("reason".into(), json!(joined));
        }
        (self.log)(&format!("{}: {reason}", self.source));
    }

    pub fn set_stat(&self, key: &str, value: Value) {
        self.stats.lock().insert(key.into(), value);
    }

    pub fn pages_fetched(&self) -> i64 {
        self.stats
            .lock()
            .get("pagesFetched")
            .and_then(Value::as_i64)
            .unwrap_or(0)
    }

    pub fn add_page(&self) {
        let n = self.pages_fetched() + 1;
        self.set_stat("pagesFetched", json!(n));
    }

    pub fn reason(&self) -> String {
        js_string(self.stats.lock().get("reason"))
    }

    pub async fn get(&self, url: &str, timeout: Option<u64>) -> CrawlResult<String> {
        let req = Req::get(url)
            .text()
            .timeout(timeout.unwrap_or(15_000))
            .header("Accept", "*/*");
        Ok(get_page(&self.transport, req, self.opts.signal.as_ref())
            .await?
            .0)
    }

    pub fn transport(&self) -> &Transport {
        &self.transport
    }

    pub async fn emit(&self, batch: Vec<Row>) -> CrawlResult<()> {
        cancellation(self.opts.signal.as_ref())?;
        let mut fresh = Vec::new();
        for raw in batch {
            let Some(row) = normalize_row(&raw, Some(self.source)).await else {
                continue;
            };
            if self.opts.filter.is_some() && !self.opts.filter(&row).await {
                continue;
            }
            let hash = js_string(row.get("info_hash"));
            let mut rows = self.rows.lock();
            if !rows.contains_key(&hash) {
                rows.insert(hash, row.clone());
                fresh.push(row);
            }
        }
        if !fresh.is_empty() {
            if let Some(on_rows) = &self.opts.on_rows {
                on_rows(fresh).await?;
            }
        }
        Ok(())
    }

    pub fn report(&self) {
        self.opts.report(Value::Object(self.stats.lock().clone()));
    }
}

pub async fn get_page(
    transport: &Transport,
    req: Req,
    signal: Option<&Signal>,
) -> CrawlResult<(String, http::HeaderMap)> {
    cancellation(signal)?;
    let response = transport(req, signal.cloned()).await?;
    cancellation(signal)?;
    if response.status >= 400 {
        return Err(http_status_error(
            &response,
            format!("HTTP {}", response.status),
        ));
    }
    let data = response.text();
    if is_challenge(&data) {
        return Err(CrawlError::new("Site returned a verification challenge"));
    }
    Ok((data, response.headers))
}

pub fn text(value: &str) -> String {
    squash(value)
}

static DETAIL_CANDIDATES: Lazy<Selector> =
    Lazy::new(|| selector(r#"a[href^="magnet:"],input[value^="magnet:"],textarea"#));

pub fn detail_hash(html: &str) -> Option<Row> {
    let doc = Html::parse_document(html);
    for el in doc.select(&DETAIL_CANDIDATES) {
        let v = el.value();
        let candidate = [v.attr("href"), v.attr("value")]
            .into_iter()
            .flatten()
            .find(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| text_of(&el));
        let hash = runtime::info_hash(&candidate);
        if !hash.is_empty() {
            return Some(runtime::row_of(
                json!({ "info_hash": hash, "magnet_link": candidate }),
            ));
        }
    }
    let all = text(&doc.root_element().text().collect::<String>());
    let value = crate::re!(r"(?i)(?-u:\b)Info\s*hash\s*:?\s*([a-f0-9]{40})(?-u:\b)")
        .captures(&all)
        .map(|m| m[1].to_string());
    let hash = runtime::info_hash(&value.unwrap_or_default());
    if hash.is_empty() {
        None
    } else {
        Some(runtime::row_of(json!({ "info_hash": hash })))
    }
}

pub fn cached_detail(c: &Context, url: &str) -> Option<Row> {
    if !c.opts.caching() {
        return None;
    }
    let mut cache = HASH_CACHE.lock();
    match cache.get(url) {
        Some((value, expires)) if *expires > now() => Some(value.clone()),
        Some(_) => {
            cache.shift_remove(url);
            None
        }
        None => None,
    }
}

pub async fn resolve_detail(c: &Context, url: &str) -> CrawlResult<Row> {
    cancellation(c.opts.signal.as_ref())?;
    let caching = c.opts.caching();
    if let Some(cached) = cached_detail(c, url) {
        return Ok(cached);
    }
    let value = detail_hash(&c.get(url, None).await?)
        .ok_or_else(|| CrawlError::new("Release has no public magnet or info hash"))?;
    if caching {
        let mut cache = HASH_CACHE.lock();
        cache.insert(url.to_string(), (value.clone(), now() + TTL));
        while cache.len() > 8192 {
            cache.shift_remove_index(0);
        }
    }
    Ok(value)
}
