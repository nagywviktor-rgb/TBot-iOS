use super::runtime::{
    self, cancellation, is_challenge, map_limit, normalize_row, now, spread, AdapterOpts, Transport,
};
use super::torrentela::{self, BASE, SOURCE};
use crate::engine::search::http::{Req, Resp};
use crate::engine::search::task::{CrawlError, CrawlResult, Signal};
use crate::engine::search::util::{js_string, squash, Row};
use crate::engine::search::Log;
use indexmap::{IndexMap, IndexSet};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use scraper::{ElementRef, Html, Selector};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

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

// Different sites have different parsers and independent cache limits.
#[derive(Default)]
struct DetailCache(Mutex<IndexMap<String, (Row, i64)>>);

impl DetailCache {
    fn get(&self, url: &str) -> Option<Row> {
        let mut cache = self.0.lock();
        match cache.get(url) {
            Some((data, expires)) if *expires > now() => Some(data.clone()),
            Some(_) => {
                cache.shift_remove(url);
                None
            }
            None => None,
        }
    }

    fn insert(&self, url: &str, row: &Row) {
        let mut cache = self.0.lock();
        cache.insert(url.to_string(), (row.clone(), now() + TTL));
        if cache.len() > 8192 {
            cache.shift_remove_index(0);
        }
    }
}

static TORRENTELA_DETAILS: Lazy<DetailCache> = Lazy::new(Default::default);
static WATCHSOMUCH_DETAILS: Lazy<DetailCache> = Lazy::new(Default::default);

pub(super) async fn resolved_link(
    mut value: Row,
    source: &str,
    title: &str,
) -> CrawlResult<(String, String)> {
    let title = if title.is_empty() {
        format!("{source} release")
    } else {
        title.to_string()
    };
    value.insert("title".into(), Value::String(title));
    let row = normalize_row(&value, source)
        .await
        .ok_or_else(|| CrawlError::new(format!("{source} release has no valid magnet")))?;
    Ok((
        row["info_hash"].as_str().unwrap_or_default().to_owned(),
        row["magnet_link"].as_str().unwrap_or_default().to_owned(),
    ))
}

pub(super) async fn resolve_detail_identity(url: &str, get: &HtmlGet) -> CrawlResult<Row> {
    cancellation(get.signal.as_ref())?;
    if let Some(cached) = TORRENTELA_DETAILS.get(url) {
        return Ok(cached);
    }
    let identity = magnet_from(&get.get(url).await?);
    cancellation(get.signal.as_ref())?;
    let identity =
        identity.ok_or_else(|| CrawlError::new("detail page has no valid torrent hash"))?;
    TORRENTELA_DETAILS.insert(url, &identity);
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
    send: Transport,
    cookies: Mutex<HashMap<String, IndexMap<String, String>>>,
    signal: Option<crate::engine::search::task::Signal>,
}

impl HtmlGet {
    pub fn new(engine: &crate::engine::Shared, opts: &AdapterOpts) -> HtmlGet {
        HtmlGet {
            budget: opts.budget.clone(),
            send: opts.transport(engine, SOURCE),
            cookies: Mutex::new(HashMap::new()),
            signal: opts.signal.clone(),
        }
    }

    async fn raw(&self, url: &str) -> CrawlResult<String> {
        cancellation(self.signal.as_ref())?;
        let origin = url::Url::parse(url)
            .map(|u| u.origin().ascii_serialization())
            .map_err(|_| CrawlError::new(format!("Invalid URL: {url}")))?;
        let mut req = Req::get(url)
            .text()
            .any_status()
            .timeout(10_000)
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
        let response = crate::engine::search::task::guarded(
            self.signal.as_ref(),
            (self.send)(req, self.signal.clone()),
        )
        .await?;
        cancellation(self.signal.as_ref())?;
        let html = response.text();
        if !url.starts_with(&format!("{BASE}/all/torrents/")) && is_challenge(&html) {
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
        Ok(html)
    }

    pub async fn get(&self, url: &str) -> CrawlResult<String> {
        let html = if crate::web::uses_session(SOURCE) {
            cancellation(self.signal.as_ref())?;
            let html = crate::engine::search::task::guarded(self.signal.as_ref(), async {
                self.budget.run(crate::web::torrentela_page(url)).await
            })
            .await?;
            cancellation(self.signal.as_ref())?;
            // The listing parser can distinguish real rows from incidental
            // challenge strings in scripts. Detail pages have no listing.
            if !url.starts_with(&format!("{BASE}/all/torrents/")) && is_challenge(&html) {
                return Err(
                    CrawlError::new("Site verification challenge").code("TBOT_SOURCE_BLOCKED")
                );
            }
            html
        } else {
            self.raw(url).await?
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
    pub larger_url: Option<String>,
    pub listing_limit: Option<String>,
    pub large_page_confirmed: bool,
    pub load_error: Option<String>,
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

// Keep one pagination track. Request a larger first page once, retaining the
// original links until we know the server actually delivered more results.
#[derive(Default)]
struct ListingPlan {
    queued: std::collections::BTreeMap<usize, String>,
    visited: HashSet<usize>,
    larger: Option<String>,
}

impl ListingPlan {
    fn add_links(&mut self, page: &Page) {
        for link in &page.next {
            let number = torrentela::page_number(link);
            if number > 1 && !self.visited.contains(&number) {
                self.queued.entry(number).or_insert_with(|| link.clone());
            }
        }
    }

    fn start(url: &str, first: &Page) -> Self {
        let mut plan = Self::default();
        plan.add_links(first);
        plan.larger = first.larger_url.clone().filter(|link| link != url);
        plan
    }

    fn adopt_larger(&mut self, page: &Page, original: &HashSet<String>) -> bool {
        let expanded = listing_keys(page);
        if expanded.len() <= original.len() || !expanded.is_superset(original) {
            return false;
        }
        // Some sites drop pagination when the page size changes. Preserve
        // previously discovered links unless a new page sequence replaces them.
        if !page.next.is_empty() || (page.large_page_confirmed && page.listing_limit.is_none()) {
            self.queued.clear();
        }
        true
    }

    fn batch(&mut self) -> Vec<String> {
        let mut urls = Vec::new();
        while urls.len() < 3 {
            let Some((number, link)) = self.queued.pop_first() else { break };
            self.visited.insert(number);
            urls.push(link);
        }
        urls
    }
}

fn listing_keys(page: &Page) -> HashSet<String> {
    page.items.iter().filter_map(|item| item.get("href")?.as_str().map(str::to_owned)).collect()
}

pub async fn fetch_torrentela_rows(
    engine: &crate::engine::Shared,
    keyword: &str,
    log: &Log,
    opts: &AdapterOpts,
) -> CrawlResult<Vec<Row>> {
    let query = clean(keyword);
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let get = HtmlGet::new(engine, opts);
    let state = Mutex::new(CrawlState::default());
    let report = || opts.report(state.lock().to_json());
    cancellation(opts.signal.as_ref())?;
    let (first_url, first_page) = match torrentela::first_page(&query, opts, &get).await {
        Ok(first) => first,
        Err(err) => {
            cancellation(opts.signal.as_ref())?;
            log(&format!("{SOURCE}: {BASE}: {}", err.message));
            let message = if err.message.is_empty() {
                "no verified endpoint"
            } else {
                &err.message
            };
            let reason = format!("{SOURCE} unavailable: {message}");
            state.lock().fail(reason.clone(), false);
            report();
            return Err(wrap_source_error(reason, Some(&err)));
        }
    };
    let base_url =
        url::Url::parse(BASE).map_err(|_| CrawlError::new(format!("Invalid URL: {BASE}")))?;
    let mut all_rows = Vec::new();
    let mut seen_items = HashSet::new();
    let mut plan = ListingPlan::start(&first_url, &first_page);
    let original = listing_keys(&first_page);
    let mut pages = vec![Some(first_page)];
    loop {
        for page in pages.into_iter().flatten() {
            cancellation(opts.signal.as_ref())?;
            plan.add_links(&page);
            {
                let mut s = state.lock();
                s.pages_fetched += 1;
                if let Some(reason) = page.load_error {
                    s.fail(reason, true);
                }
                if let Some(limit) = page.listing_limit {
                    s.listing_limit = Some(limit);
                }
            }
            let mut candidates = Vec::new();
            for item in page.items {
                let key = crate::engine::search::util::str_or_empty(runtime::first_truthy(
                    &item,
                    &["info_hash", "magnet_link", "href", "title"],
                ));
                if key.is_empty() || !seen_items.insert(key) {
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
                probe.insert("source".into(), json!(SOURCE));
                Ok::<_, CrawlError>(opts.filter(&probe).await.then_some(item))
            })
            .await?
            .into_iter()
            .flatten()
            .collect();
            let resolved = map_limit(relevant, 4, |item, _| {
                resolve_item(&base_url, &state, opts, item)
            })
            .await?;
            let rows = runtime::dedupe_rows(resolved.into_iter().flatten().collect()).await;
            all_rows.extend(rows.iter().cloned());
            if !rows.is_empty() {
                if let Some(on_rows) = &opts.on_rows {
                    on_rows(rows).await?;
                }
            }
            report();
        }
        opts.budget.check()?;
        cancellation(opts.signal.as_ref())?;
        let stop = state.lock().rate_limit_error.clone();
        if let Some(err) = stop {
            report();
            return Err(err);
        }
        if let Some(url) = plan.larger.take() {
            let expanded = match get.get(&url).await {
                Ok(html) => torrentela::parse_torrentela_page(&html, &url).await,
                Err(err) => Err(err),
            };
            match expanded {
                Ok(page) => {
                    if plan.adopt_larger(&page, &original) {
                        state.lock().listing_limit = None;
                    }
                    // Even a reordered listing can supply new releases.
                    pages = vec![Some(page)];
                    continue;
                }
                Err(err) if matches!(err.status, Some(400 | 404 | 422)) => {
                    // Unsupported page size. The normal listing is still valid.
                }
                Err(err) => {
                    cancellation(opts.signal.as_ref())?;
                    opts.budget.stop(&err);
                    state.lock().fail(format!("search page unavailable ({})", err.message), true);
                    report();
                    opts.budget.check()?;
                }
            }
        }
        let chunk = plan.batch();
        if chunk.is_empty() {
            break;
        }
        pages = map_limit(chunk, 3, |url, _| {
            let get = &get;
            let state = &state;
            async move {
                let result = match get.get(&url).await {
                    Ok(html) => torrentela::parse_torrentela_page(&html, &url).await,
                    Err(e) => Err(e),
                };
                match result {
                    Ok(page) => Ok(Some(page)),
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
    }
    report();
    let rows = runtime::dedupe_rows(all_rows).await;
    let s = state.into_inner();
    if let Some(err) = s.rate_limit_error {
        return Err(err);
    }
    if rows.is_empty() && s.failed_requests > 0 {
        return Err(wrap_source_error(format!("{}: {}", SOURCE, s.reason), None));
    }
    log(&format!(
        "{}: {} unique releases across {} pages{}.",
        SOURCE,
        rows.len(),
        s.pages_fetched,
        if s.partial { " (partial)" } else { "" }
    ));
    Ok(rows)
}

async fn resolve_item(
    base: &url::Url,
    state: &Mutex<CrawlState>,
    opts: &AdapterOpts,
    item: Row,
) -> CrawlResult<Option<Row>> {
    cancellation(opts.signal.as_ref())?;
    let attempt: CrawlResult<Option<Row>> = async {
        let mut row = normalize_row(&item, SOURCE).await;
        let href = crate::engine::search::util::str_or_empty(item.get("href"));
        if row.is_none() && !href.is_empty() {
            let detail = base
                .join(&href)
                .map_err(|_| CrawlError::new(format!("Invalid URL: {href}")))?;
            if detail.origin() != base.origin() {
                return Err(CrawlError::new("detail link changed to an unverified host"));
            }
            if let Some(data) = TORRENTELA_DETAILS.get(detail.as_str()) {
                row = normalize_row(&spread(&item, &data), SOURCE).await;
            } else {
                let link = torrentela::pending_link(detail.path())?;
                *state.lock().deferred_details.get_or_insert(0) += 1;
                let mut pending = item;
                pending.insert("magnet_link".into(), json!(link));
                return Ok(normalize_row(&pending, SOURCE).await);
            }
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
        let mut stats = self.stats.lock();
        let pages = stats
            .get("pagesFetched")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        stats.insert("pagesFetched".into(), json!(pages + 1));
    }

    pub fn reason(&self) -> String {
        js_string(self.stats.lock().get("reason"))
    }

    pub async fn get(&self, url: &str) -> CrawlResult<String> {
        let req = Req::get(url).text().timeout(15_000).header("Accept", "*/*");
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
            let Some(row) = normalize_row(&raw, self.source).await else {
                continue;
            };
            if !self.opts.filter(&row).await {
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

pub(super) fn cached_detail(url: &str) -> Option<Row> {
    WATCHSOMUCH_DETAILS.get(url)
}

pub(super) async fn resolve_detail(c: &Context, url: &str) -> CrawlResult<Row> {
    cancellation(c.opts.signal.as_ref())?;
    if let Some(cached) = cached_detail(url) {
        return Ok(cached);
    }
    let value = detail_hash(&c.get(url).await?)
        .ok_or_else(|| CrawlError::new("Release has no public magnet or info hash"))?;
    WATCHSOMUCH_DETAILS.insert(url, &value);
    Ok(value)
}

#[cfg(test)]
mod detail_tests {
    use super::*;

    #[test]
    fn larger_listing_replaces_only_verified_page_sequences() {
        let url = "https://torrentela.com/all/torrents/test.html";
        let first = Page {
            items: vec![runtime::row_of(json!({"href":"one"}))],
            next: vec![format!("{url}?page=2"), format!("{url}?page=3")],
            larger_url: Some(format!("{url}?i=250")),
            ..Page::default()
        };
        let keys = listing_keys(&first);
        let mut plan = ListingPlan::start(url, &first);
        assert_eq!(plan.larger.take(), first.larger_url);
        assert!(!plan.adopt_larger(&first, &keys));
        assert_eq!(plan.batch(), first.next);
        plan.add_links(&first);
        assert!(plan.batch().is_empty());

        let mut plan = ListingPlan::start(url, &first);
        let mut bigger = first.clone();
        bigger.items.push(runtime::row_of(json!({"href":"two"})));
        bigger.next = vec![format!("{url}?page=2&i=250")];
        assert!(plan.adopt_larger(&bigger, &keys));
        plan.add_links(&bigger);
        assert_eq!(plan.batch(), bigger.next);
        bigger.next.clear();
        let mut fallback = ListingPlan::start(url, &first);
        assert!(fallback.adopt_larger(&bigger, &keys));
        assert_eq!(fallback.batch(), first.next);
        let mut complete = ListingPlan::start(url, &first);
        bigger.large_page_confirmed = true;
        assert!(complete.adopt_larger(&bigger, &keys));
        assert!(complete.batch().is_empty());
    }

    #[tokio::test]
    async fn deferred_and_cached_links_stay_on_the_verified_host() {
        let base = url::Url::parse(BASE).unwrap();
        let state = Mutex::new(CrawlState::default());
        let opts = AdapterOpts::default();
        let href = "/torrent/987654/example.html";
        let item = |path: &str| runtime::row_of(json!({"title":"Sample", "href":path}));
        let pending = resolve_item(&base, &state, &opts, item(href))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pending["magnet_link"], format!("pending:torrentela:{href}"));
        assert_eq!(state.lock().deferred_details, Some(1));

        let url = base.join(href).unwrap();
        let hash = "01234567".repeat(5);
        let detail = magnet_from(&format!(r#"<input name="infohash" value="{hash}">"#)).unwrap();
        TORRENTELA_DETAILS.insert(url.as_str(), &detail);
        assert!(cached_detail(url.as_str()).is_none());
        let row = resolve_item(&base, &state, &opts, item(href))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row["info_hash"], hash);
        assert_eq!(state.lock().deferred_details, Some(1));
        let foreign = item("https://example.invalid/torrent/987654/example.html");
        assert!(resolve_item(&base, &state, &opts, foreign)
            .await
            .unwrap()
            .is_none());
        assert!(state.lock().partial);
    }

    #[tokio::test]
    async fn detail_parsers_use_the_same_validated_output() {
        let hash = "89abcdef".repeat(5);
        assert!(magnet_from(&format!(
            r#"<input name="infohash" value="{}">"#,
            "b".repeat(40)
        ))
        .is_none());
        let magnet = format!("magnet:?xt=urn:btih:{hash}");
        let a = magnet_from(&format!(r#"<a href="{magnet}"></a>"#)).unwrap();
        let b = detail_hash(&format!("<textarea>{magnet}</textarea>")).unwrap();
        for (source, detail) in [(SOURCE, a), ("WatchSoMuch", b)] {
            assert_eq!(
                resolved_link(detail, source, "").await.unwrap(),
                (hash.clone(), magnet.clone())
            );
            assert!(resolved_link(Row::new(), source, "Title").await.is_err());
        }
    }
}
