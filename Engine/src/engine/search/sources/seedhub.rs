use super::browser;
use super::indexers::{selector as sel, text_of};
use crate::engine::search::crawl_utils::{guess_category, limit_concurrency_with_pacing};
use crate::engine::search::http::{self, waf, Req};
use crate::engine::search::library::write::save_torrents;
use crate::engine::search::scheduler::is_rate_limit_error;
use crate::engine::search::task::{CrawlError, CrawlResult};
use crate::engine::search::util::{
    decode_uri_component, encode_uri_component, format_bytes, now_ms, sha1_hex, squash, Row,
};
use crate::engine::search::{Log, ReportFn};
use crate::engine::shared;
use crate::engine::Shared;
use crate::re;
use futures::future::{BoxFuture, FutureExt};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use scraper::{ElementRef, Html};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

const SOURCE: &str = "SeedHub";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
// Only elapsed search time pauses. Site embargoes always use wall time.
fn search_now() -> i64 {
    let paused = crate::engine::search::task::current_signal()
        .map(|s| s.verification_elapsed().as_millis() as i64)
        .unwrap_or(0);
    now_ms().saturating_sub(paused)
}
static VERIFIED_UNTIL: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
fn verified(started: i64) {
    waf::verified_session(SOURCE, started);
    VERIFIED_UNTIL.store(
        now_ms() + 5 * 60 * 1000,
        std::sync::atomic::Ordering::Relaxed,
    );
}
fn verified_session() -> bool {
    crate::web::uses_session(SOURCE)
        && VERIFIED_UNTIL.load(std::sync::atomic::Ordering::Relaxed) > now_ms()
}
const OVERALL_DEADLINE_MS: i64 = 30_000;
pub const AXIOS_BLOCKED_TTL_MS: i64 = 30 * 60 * 1000;

#[derive(Default)]
struct Limiter {
    in_flight: u32,
    next_allowed: i64,
    cooldown_until: i64,
}
const MAX_IN_FLIGHT: u32 = 2;
const GAP_MS: i64 = 350;
static LIMITER: Lazy<Arc<Mutex<Limiter>>> = Lazy::new(|| Arc::new(Mutex::new(Limiter::default())));
static SKIP_AXIOS_UNTIL: Lazy<Mutex<i64>> = Lazy::new(|| Mutex::new(0));

struct Slot {
    limiter: Arc<Mutex<Limiter>>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut limiter = self.limiter.lock();
        limiter.in_flight = limiter.in_flight.saturating_sub(1);
    }
}

impl Slot {
    async fn next_request(&self, deadline_at: Option<i64>) -> CrawlResult<()> {
        admit(&self.limiter, deadline_at, false).await
    }
}

async fn admit(
    limiter: &Mutex<Limiter>,
    deadline_at: Option<i64>,
    reserve_slot: bool,
) -> CrawlResult<()> {
    loop {
        crate::engine::search::task::throw_if_cancelled()?;
        let now = now_ms();
        let deadline = deadline_at.unwrap_or(i64::MAX);
        if search_now() >= deadline {
            return Err(CrawlError::new(
                "SeedHub: overall search deadline exceeded while waiting for a rate-limit slot",
            ));
        }
        let wait = {
            let mut l = limiter.lock();
            if now < l.cooldown_until {
                let mut err =
                    CrawlError::new("SeedHub is cooling down after a rate limit; try later.")
                        .status(429)
                        .rate_limited();
                err.retry_after = Some(((l.cooldown_until - now + 999) / 1000).to_string());
                return Err(err);
            } else if (!reserve_slot || l.in_flight < MAX_IN_FLIGHT) && now >= l.next_allowed {
                if reserve_slot {
                    l.in_flight += 1;
                }
                l.next_allowed = now + GAP_MS;
                return Ok(());
            } else {
                let w = if reserve_slot && l.in_flight >= MAX_IN_FLIGHT {
                    40
                } else {
                    (l.next_allowed - now).max(20)
                };
                w.min((deadline - search_now()).max(0))
            }
        };
        crate::engine::search::task::delay(wait.max(0) as u64).await?;
    }
}

async fn acquire_on(limiter: Arc<Mutex<Limiter>>, deadline_at: Option<i64>) -> CrawlResult<Slot> {
    admit(&limiter, deadline_at, true).await?;
    Ok(Slot { limiter })
}

async fn acquire(deadline_at: Option<i64>) -> CrawlResult<Slot> {
    acquire_on(LIMITER.clone(), deadline_at).await
}

fn check_waf_response(html: &str, log: &dyn Fn(&str)) -> bool {
    let blocked = waf::check_waf_response(SOURCE, html, log);
    if blocked {
        VERIFIED_UNTIL.store(0, std::sync::atomic::Ordering::Relaxed);
    }
    blocked
}

pub fn should_skip_axios_probe() -> bool {
    crate::web::uses_session("SeedHub") || now_ms() < *SKIP_AXIOS_UNTIL.lock()
}

pub fn remember_browser_required() {
    *SKIP_AXIOS_UNTIL.lock() = now_ms() + AXIOS_BLOCKED_TTL_MS;
}

pub fn remember_axios_succeeded() {
    *SKIP_AXIOS_UNTIL.lock() = 0;
}

fn refuses_plain_requests(err: &CrawlError) -> bool {
    err.status == Some(403) || err.code_is("TBOT_SOURCE_BLOCKED")
}

async fn load_result_page_on<H, B>(
    limiter: &Mutex<Limiter>,
    http: impl FnOnce() -> H,
    chrome: impl FnOnce() -> B,
) -> CrawlResult<(String, bool)>
where
    H: std::future::Future<Output = CrawlResult<String>>,
    B: std::future::Future<Output = CrawlResult<String>>,
{
    if !should_skip_axios_probe() {
        match http().await {
            Ok(html) => return Ok((html, false)),
            Err(err) => {
                crate::engine::search::task::throw_if_cancelled()?;
                if is_rate_limit_error(&err) {
                    if !err.message.to_ascii_lowercase().contains("cooling down") {
                        resolution_cooldown(limiter, &err);
                    }
                    return Err(err);
                }
                if refuses_plain_requests(&err) {
                    remember_browser_required();
                }
            }
        }
    }
    Ok((chrome().await?, true))
}

async fn load_result_page<H, B>(
    http: impl FnOnce() -> H,
    chrome: impl FnOnce() -> B,
) -> CrawlResult<(String, bool)>
where
    H: std::future::Future<Output = CrawlResult<String>>,
    B: std::future::Future<Output = CrawlResult<String>>,
{
    load_result_page_on(&LIMITER, http, chrome).await
}

pub fn clamp_to_deadline(desired_ms: i64, deadline_at: i64, now: i64) -> i64 {
    let remaining = deadline_at - now;
    if remaining <= 0 {
        0
    } else {
        desired_ms.min(remaining)
    }
}

async fn budgeted<T, F: std::future::Future<Output = CrawlResult<T>>>(
    deadline_at: i64,
    desired_ms: i64,
    work: impl FnOnce(u64) -> F,
) -> CrawlResult<T> {
    let remaining = clamp_to_deadline(desired_ms, deadline_at, search_now());
    if remaining <= 0 {
        return Err(
            CrawlError::new("SeedHub: overall search deadline exceeded").code("ECONNABORTED")
        );
    }
    crate::engine::search::task::guarded(None, async {
        let signal=crate::engine::search::task::current_signal().unwrap_or_default();
        tokio::select!{
            page=work(remaining as u64)=>page,
            _=signal.wait_budget(Duration::from_millis(remaining as u64))=>
                Err(CrawlError::new(format!("SeedHub: timeout of {remaining}ms exceeded")).code("ECONNABORTED"))
        }
    })
    .await
}

fn parent_element<'a>(el: &ElementRef<'a>) -> Option<ElementRef<'a>> {
    el.parent().and_then(ElementRef::wrap)
}

fn magnet_count(doc: &Html) -> Option<usize> {
    doc.select(&sel("a.seed-tab")).find_map(|tab| {
        let text = text_of(&tab);
        re!(r"磁力\s*[(（]\s*([0-9]+)\s*[)）]")
            .captures(&text)
            .and_then(|c| c[1].parse().ok())
    })
}

pub fn has_complete_magnet_list(html: &str) -> bool {
    if html.is_empty() {
        return false;
    }
    let doc = Html::parse_document(html);
    let count = magnet_count(&doc);
    let links: Vec<ElementRef> = doc
        .select(&sel(r#".seed-list a[href*="link_start"]"#))
        .collect();
    let expected = count.unwrap_or(0);
    let h1 = doc
        .select(&sel("h1"))
        .next()
        .map(|e| text_of(&e))
        .unwrap_or_default();
    if h1.trim().is_empty() || expected == 0 || links.len() != expected {
        return false;
    }
    let mut seen = HashSet::new();
    links.iter().all(|link| {
        let href = link.value().attr("href").unwrap_or("");
        let Some(decoded) = decode_uri_component(href) else {
            return false;
        };
        let seed_id = re!(r"[?&]seed_id=([0-9]+)(?:&|$)")
            .captures(href)
            .map(|c| c[1].to_string());
        let title = link
            .value()
            .attr("title")
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| text_of(link));
        let size_text = parent_element(link)
            .map(|p| {
                p.select(&sel("code.size"))
                    .map(|e| text_of(&e))
                    .collect::<String>()
            })
            .unwrap_or_default();
        let size = re!(r"(?i)([0-9]+\.?[0-9]*)\s*[TGMK]B?")
            .captures(&size_text)
            .and_then(|c| c[1].parse::<f64>().ok());
        let Some(seed_id) = seed_id else { return false };
        if seen.contains(&seed_id)
            || !re!(r"(?i)(磁力|magnet)").is_match(&decoded)
            || title.trim().is_empty()
            || !size.is_some_and(|s| s.is_finite() && s > 0.0)
        {
            return false;
        }
        seen.insert(seed_id);
        true
    })
}

fn collect_movie_cards(html: &str) -> Vec<Value> {
    let doc = Html::parse_document(html);
    let base = url::Url::parse("https://sidhub.cc").expect("static url");
    let mut seen = HashSet::new();
    let mut cards = Vec::new();
    for el in doc.select(&sel(r#"a[href*="/movies/"]"#)) {
        let href = el.value().attr("href").unwrap_or("");
        let Some(joined) = base.join(href).ok().filter(on_seedhub) else {
            continue;
        };
        let full = joined.to_string();
        if re!(r"/movies/[0-9]+/").is_match(&full) && seen.insert(full.clone()) {
            let link_text = squash(&format!(
                "{} {}",
                el.value().attr("title").unwrap_or(""),
                text_of(&el)
            ));
            let parent_text = parent_element(&el)
                .map(|p| squash(&text_of(&p)))
                .unwrap_or_default();
            let text = if !parent_text.is_empty() && parent_text.chars().count() <= 400 {
                parent_text
            } else {
                link_text
            };
            cards.push(json!({ "url": full, "text": text }));
        }
    }
    cards
}

async fn apply_listing_filter(
    items: Vec<Value>,
    listing_filter: &Option<Value>,
    log: &Log,
) -> CrawlResult<Vec<Value>> {
    let Some(filter) = listing_filter else {
        return Ok(items);
    };
    if items.is_empty() {
        return Ok(items);
    }
    let mut options = filter.clone();
    if !filter
        .get("exactPickMeta")
        .is_some_and(crate::engine::search::util::truthy)
    {
        let pick = shared::call(
            "stack-filter.pickMetaFromSearch",
            json!([filter.get("query"), filter.get("category")]),
        )
        .await
        .map_err(CrawlError::new)?;
        options["exactPickMeta"] = pick;
    }
    let kept = shared::call(
        "stack-filter.filterListingCards",
        json!([items, null, options]),
    )
    .await
    .map_err(CrawlError::new)?;
    let kept = kept.as_array().cloned().unwrap_or_default();
    if kept.len() != items.len() {
        log(&format!(
            "SeedHub: listing smart-filter kept {}/{}",
            kept.len(),
            items.len()
        ));
    }
    Ok(kept)
}

fn explicit_empty(html: &str) -> bool {
    re!(r"(?i)暂无资源|没有找到|未找到相关|暂无搜索结果|没有相关|no (?:matching )?(?:results|resources)(?: were)? found|磁力\s*[(（]0[)）]").is_match(&Html::parse_document(html).root_element().text().collect::<String>())
}
fn validated_listing(html: &str) -> CrawlResult<Vec<Value>> {
    if let Some(error) = resolution_page_error(html) {
        return Err(error);
    }
    let cards = collect_movie_cards(html);
    if cards.is_empty() && !explicit_empty(html) {
        return Err(CrawlError::new("Unrecognized SeedHub listing layout.").code("TBOT_LAYOUT"));
    }
    Ok(cards)
}
fn parse_detail(html: &str, keyword: &str) -> CrawlResult<(Vec<Row>, bool)> {
    let doc = Html::parse_document(html);
    let expected = magnet_count(&doc);
    let page_title = doc
        .select(&sel("h1"))
        .next()
        .map(|e| squash(&re!(r"^\s*#\s*").replace(&text_of(&e), "")))
        .unwrap_or_default();
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for el in doc.select(&sel(r#"a[href*="link_start"]"#)) {
        let href = el.value().attr("href").unwrap_or("").to_string();
        if seen.contains(&href) {
            continue;
        }
        let decoded = decode_uri_component(&href).unwrap_or_else(|| href.clone());
        if !re!(r"(?i)(磁力|magnet)").is_match(&decoded) {
            continue;
        }
        let seed_id = re!(r"seed_id=([0-9]+)")
            .captures(&href)
            .or_else(|| re!(r"redirect_to=([^&]+)").captures(&href))
            .map(|c| c[1].to_string());
        let Some(seed_id) = seed_id else { continue };
        let own = el
            .value()
            .attr("title")
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| text_of(&el));
        let full_title = squash(if own.is_empty() { &page_title } else { &own });
        let size_text = parent_element(&el)
            .map(|p| {
                p.select(&sel("code.size"))
                    .map(|e| text_of(&e))
                    .collect::<String>()
            })
            .unwrap_or_default()
            .trim()
            .to_string();
        let size_match = if size_text.is_empty() {
            None
        } else {
            re!(r"(?i)([0-9]+\.?[0-9]*)\s*([TGMK])(?:i?B)?").captures(&size_text)
        }
        .or_else(|| re!(r"(?i)\[([0-9]+\.?[0-9]*)\s*([TGM](?:i?B)?|Ki?B)\]").captures(&full_title));
        let size = size_match
            .map(|m| {
                let n: f64 = m[1].parse().unwrap_or(0.0);
                let mult = match m[2].as_bytes().first().map(|b| b.to_ascii_uppercase()) {
                    Some(b'T') => 1024f64.powi(4),
                    Some(b'G') => 1024f64.powi(3),
                    Some(b'M') => 1024f64.powi(2),
                    Some(b'K') => 1024.0,
                    _ => 1.0,
                };
                (n * mult).round() as i64
            })
            .unwrap_or(0);
        if size == 0 {
            continue;
        }
        seen.insert(href.clone());
        let pending = format!("pending:seedhub:{seed_id}:{}", encode_uri_component(&href));
        let hash = sha1_hex(&pending);
        let stripped =
            re!(r"(?i)\[[0-9]+\.?[0-9]*\s*(?:[TGM](?:i?B)?|Ki?B)\]").replace_all(&full_title, "");
        let stripped = squash(&re!(r"\[\.\.\..*?\]").replace_all(&stripped, ""));
        let mut clean = if !stripped.is_empty() {
            stripped
        } else if !page_title.is_empty() {
            page_title.clone()
        } else {
            keyword.to_string()
        };
        if !page_title.is_empty()
            && re!(r"[a-zA-Z]").is_match(&page_title)
            && !re!(r"[a-zA-Z]").is_match(&clean)
        {
            clean = squash(&format!("{page_title} {clean}"));
        }
        let mut row = Row::new();
        row.insert("title".into(), json!(clean));
        row.insert("info_hash".into(), json!(hash));
        row.insert("magnet_link".into(), json!(pending));
        row.insert("alist_path".into(), json!(format!("seedhub:{seed_id}")));
        row.insert("size_bytes".into(), json!(size));
        row.insert("size_text".into(), json!(format_bytes(size as f64)));
        row.insert("seeders".into(), json!(0));
        row.insert("leechers".into(), json!(0));
        row.insert("category".into(), json!(guess_category(&clean)));
        row.insert("source".into(), json!(SOURCE));
        row.insert("published_date".into(), Value::Null);
        rows.push(row);
    }
    if rows.is_empty() && expected != Some(0) && (expected.is_some() || !explicit_empty(html)) {
        return Err(CrawlError::new("Unrecognized SeedHub detail layout.").code("TBOT_LAYOUT"));
    }
    let incomplete = expected.is_some_and(|n| rows.len() < n);
    Ok((rows, incomplete))
}

async fn fetch_html(engine: &Shared, url: &str, timeout_ms: i64) -> CrawlResult<String> {
    let req = Req::get(url)
        .header("User-Agent", UA)
        .timeout(timeout_ms.max(1) as u64)
        .text();
    Ok(http::send(engine, Some(SOURCE), req, None).await?.text())
}

pub async fn search(
    engine: &Shared,
    keyword: &str,
    log: &Log,
    shared_seen: Arc<Mutex<HashSet<String>>>,
    listing_filter: Option<Value>,
    report: Option<ReportFn>,
) -> CrawlResult<usize> {
    let log_fn = |m: &str| log(m);

    if let Some(err) = waf::cooldown_error(SOURCE, &log_fn) {
        return Err(err);
    }
    log(&format!("Querying SeedHub for \"{keyword}\"..."));
    let result = run(engine, keyword, log, shared_seen, listing_filter, report).await;
    if let Err(err) = &result {
        if !err.code_is("TBOT_CANCELLED") {
            check_waf_response(&err.message, &log_fn);
            log(&format!("SeedHub search failed: {}", err.message));
        }
    }
    result
}

async fn run(
    engine: &Shared,
    keyword: &str,
    log: &Log,
    shared_seen: Arc<Mutex<HashSet<String>>>,
    listing_filter: Option<Value>,
    report: Option<ReportFn>,
) -> CrawlResult<usize> {
    let log_fn = |m: &str| log(m);
    let list_url = format!("https://sidhub.cc/s/{}/", encode_uri_component(keyword));
    let started = now_ms();
    let deadline_at = search_now() + OVERALL_DEADLINE_MS;
    let search_timeout = clamp_to_deadline(22_000, deadline_at, search_now());
    if search_timeout <= 0 {
        return Err(CrawlError::new(
            "SeedHub: overall search deadline exceeded before the search page could be fetched",
        ));
    }
    let mut cards: Vec<Value> = Vec::new();
    let mut tried_axios = false;
    if should_skip_axios_probe() {
        log("SeedHub: skipping axios list fetch (Chrome recently required); probing again after TTL");
    } else {
        tried_axios = true;
        let slot = acquire(Some(deadline_at)).await?;
        let fetched = budgeted(deadline_at, 22_000, |timeout| {
            fetch_html(engine, &list_url, timeout as i64)
        })
        .await;
        drop(slot);
        match fetched {
            Ok(html) => {
                if let Some(err) = resolution_page_error(&html).filter(|e| e.rate_limited) {
                    log("SeedHub: rate-limited on search page (HTTP). Setting cooldown without launching Chrome.");
                    resolution_cooldown(&LIMITER, &err);
                    return Err(err);
                }
                if html.len() > 500 && !waf::looks_like_waf_html(&html) {
                    cards =
                        super::runtime::blocking(move || Ok(collect_movie_cards(&html))).await?;
                }
            }
            Err(err) => {
                crate::engine::search::task::throw_if_cancelled()?;
                if is_rate_limit_error(&err) {
                    log(&format!(
                        "SeedHub: axios list fetch rate-limited ({}); skipping Chrome fallback.",
                        err.message
                    ));
                    resolution_cooldown(&LIMITER, &err);
                    return Err(err);
                }
                if refuses_plain_requests(&err) {
                    remember_browser_required();
                }
                log(&format!(
                    "SeedHub: axios list fetch failed ({}); falling back to Puppeteer",
                    err.message
                ));
            }
        }
        if !cards.is_empty() {
            remember_axios_succeeded();
        }
    }
    if cards.is_empty() {
        let slot = acquire(Some(deadline_at)).await?;
        let rendered = budgeted(deadline_at, 22_000, |timeout| {
            browser::seedhub_page_html(engine, &list_url, timeout, false)
        })
        .await;
        drop(slot);
        let content = rendered?;
        if check_waf_response(&content, &log_fn) {
            log("SeedHub: Cloudflare/WAF block detected on search page. Setting 60s cooldown.");
            return Err(CrawlError::new(
                "SeedHub blocked the search page (Cloudflare). Try again in a minute.",
            ));
        }
        cards = super::runtime::blocking(move || validated_listing(&content)).await?;
        verified(started);
        if tried_axios && !cards.is_empty() {
            remember_browser_required();
        }
    }
    let mut fresh = Vec::new();
    {
        let mut seen = shared_seen.lock();
        for card in cards {
            let url = card
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if url.is_empty() || seen.contains(&url) {
                continue;
            }
            seen.insert(url);
            fresh.push(card);
        }
    }
    let filtered = apply_listing_filter(fresh, &listing_filter, log).await?;
    let urls: Vec<String> = filtered
        .iter()
        .filter_map(|c| c.get("url").and_then(Value::as_str).map(str::to_string))
        .collect();
    if urls.is_empty() {
        log(&format!("SeedHub: no results for \"{keyword}\""));
        return Ok(0);
    }
    log(&format!(
        "SeedHub: found {} new movie pages, fetching titles and sizes concurrently...",
        urls.len()
    ));
    let checkpoints =
        crate::engine::search::library::write::current_context().map(|ctx| ctx.checkpoints.clone());
    let saved_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let unique = Arc::new(Mutex::new(HashSet::<String>::new()));
    let eligible = urls.len();
    let listing_capped = eligible > 10;
    let blocked = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let throttled = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let other_failed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let first_error: Arc<Mutex<Option<CrawlError>>> = Arc::default();
    let attempted = urls.len().min(10);
    let tasks: Vec<_> = urls
        .into_iter()
        .take(10)
        .map(|movie_url| {
            let checkpoints = checkpoints.clone();
            let saved_count = saved_count.clone();
            let unique = unique.clone();
            let blocked = blocked.clone();
            let throttled = throttled.clone();
            let other_failed = other_failed.clone();
            let first_error = first_error.clone();
            let log = log.clone();
            let engine = engine.clone();
            let keyword = keyword.to_string();
            move || async move {
                if checkpoints
                    .as_ref()
                    .is_some_and(|c| c.lock().seed.contains(&movie_url))
                {
                    return;
                }
                let outcome: CrawlResult<()> = async {
                    let timeout = clamp_to_deadline(16_000, deadline_at, search_now());
                    if timeout <= 0 {
                        return Err(CrawlError::new("SeedHub: overall search deadline exceeded")
                            .code("ECONNABORTED"));
                    }

                    let (mut content, from_browser) = load_result_page(
                        || async {
                            let _slot = acquire(Some(deadline_at)).await?;
                            budgeted(deadline_at, 16_000, |timeout| {
                                fetch_html(&engine, &movie_url, timeout as i64)
                            })
                            .await
                        },
                        || async {
                            let _slot = acquire(Some(deadline_at)).await?;
                            budgeted(deadline_at, 16_000, |timeout| {
                                browser::seedhub_page_html(&engine, &movie_url, timeout, true)
                            })
                            .await
                        },
                    )
                    .await?;
                    if !from_browser {
                        if let Some(err) =
                            resolution_page_error(&content).filter(|e| e.rate_limited)
                        {
                            resolution_cooldown(&LIMITER, &err);
                            return Err(err);
                        }
                    }
                    let complete = if from_browser {
                        true
                    } else {
                        let (html, ready) = super::runtime::blocking(move || {
                            let ready = has_complete_magnet_list(&content);
                            Ok((content, ready))
                        })
                        .await?;
                        content = html;
                        ready
                    };
                    if !complete {
                        crate::engine::search::task::throw_if_cancelled()?;
                        let slot = acquire(Some(deadline_at)).await?;
                        let rendered = budgeted(deadline_at, 16_000, |timeout| {
                            browser::seedhub_page_html(&engine, &movie_url, timeout, true)
                        })
                        .await;
                        drop(slot);
                        match rendered {
                            Ok(rendered) => content = rendered,
                            Err(err) if err.code_is("TBOT_CANCELLED") => return Err(err),
                            Err(err) => log(&format!(
                                "SeedHub: {} ({}); using the HTTP page as delivered",
                                err.message, movie_url
                            )),
                        }
                    }
                    let log_fn = |m: &str| log(m);
                    if check_waf_response(&content, &log_fn) {
                        log("SeedHub: hit Cloudflare rate-limit/WAF page — global cooldown 60s");
                        blocked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        throttled.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        return Ok(());
                    }
                    let (rows, incomplete) =
                        super::runtime::blocking(move || parse_detail(&content, &keyword)).await?;
                    let rows = rows
                        .into_iter()
                        .filter(|row| {
                            row.get("magnet_link")
                                .and_then(Value::as_str)
                                .is_some_and(|s| unique.lock().insert(s.to_string()))
                        })
                        .collect();
                    let saved = save_torrents(&engine, rows)
                        .await
                        .map_err(|e| CrawlError::new(e).code("TBOT_STORAGE"))?;
                    saved_count.fetch_add(saved, std::sync::atomic::Ordering::Relaxed);
                    if incomplete {
                        // Keep the usable rows, but do not mark an unfinished page as done.
                        return Err(
                            CrawlError::new("SeedHub returned an incomplete magnet list.")
                                .code("TBOT_LAYOUT"),
                        );
                    }
                    if let Some(checkpoints) = &checkpoints {
                        let mut pages = checkpoints.lock();
                        if pages.seed.len() < 64 {
                            pages.seed.insert(movie_url.clone());
                        }
                    }
                    Ok(())
                }
                .await;
                if let Err(err) = outcome {
                    if err.code_is("TBOT_CANCELLED") {
                        return;
                    }
                    if is_rate_limit_error(&err) {
                        if !err.message.contains("cooling down") {
                            resolution_cooldown(&LIMITER, &err);
                        }
                        first_error.lock().replace(err.clone());
                        throttled.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    } else {
                        other_failed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        first_error.lock().get_or_insert_with(|| err.clone());
                    }
                    log(&format!("SeedHub detail page error: {}", err.message));
                }
            }
        })
        .collect();
    limit_concurrency_with_pacing(tasks, 3, 120).await;
    crate::engine::search::task::throw_if_cancelled()?;
    let blocked = blocked.load(std::sync::atomic::Ordering::SeqCst);
    let throttled = throttled.load(std::sync::atomic::Ordering::SeqCst);
    let other_failed = other_failed.load(std::sync::atomic::Ordering::SeqCst);
    let total_failed = throttled + other_failed;
    if attempted > 0 && blocked == attempted {
        return Err(CrawlError::new(
            "SeedHub blocked every result page (Cloudflare). Try again in a minute.",
        ));
    }
    if attempted > 0 && throttled == 0 && other_failed == attempted {
        let err = first_error
            .lock()
            .clone()
            .unwrap_or_else(|| CrawlError::new("SeedHub failed to load every result page."));
        if let Some(report) = &report {
            report(
                json!({ "partial": true, "pagesRequested": attempted, "pagesFetched": 0,
                "reason": format!("SeedHub failed to load all {attempted} result pages ({}).", err.message) }),
            );
        }
        return Err(err);
    }
    if let Some(report) = &report {
        let reason = if total_failed == 0 {
            if listing_capped {
                format!("Checked the first {attempted} of {eligible} eligible pages.")
            } else {
                String::new()
            }
        } else if throttled > 0 && other_failed > 0 {
            format!("SeedHub rate-limited {throttled} and failed {other_failed} of {attempted} result pages, so some releases may be missing.")
        } else if throttled > 0 {
            format!("SeedHub rate-limited {throttled} of {attempted} result pages, so some releases may be missing.")
        } else {
            format!("SeedHub failed to load {other_failed} of {attempted} result pages, so some releases may be missing.")
        };
        report(
            json!({ "partial": total_failed>0||listing_capped, "listingLimit":listing_capped,"eligible":eligible, "pagesRequested": attempted, "pagesFetched": attempted.saturating_sub(total_failed),
            "reason": reason }),
        );
    }
    if throttled > 0 {
        return Err(first_error
            .lock()
            .clone()
            .unwrap_or_else(|| CrawlError::new("SeedHub rate limited.").rate_limited()));
    }
    let saved = saved_count.load(std::sync::atomic::Ordering::Relaxed);
    log(&format!("SeedHub: saved {saved} torrents."));
    Ok(saved)
}

fn decode_candidate(candidate: &str) -> Option<String> {
    use base64::Engine;

    let bytes = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(candidate.trim_end_matches('='))
        .ok()?;
    let decoded = String::from_utf8_lossy(&bytes).into_owned();
    (decoded.starts_with("magnet:")
        || decoded.starts_with("http:")
        || decoded.starts_with("https:"))
    .then_some(decoded)
}

fn base64_link(text: &str) -> Option<String> {
    for m in re!(r#"["']([a-zA-Z0-9+/=]{10,})["']"#).captures_iter(text) {
        let candidate = &m[1];
        if candidate.starts_with("bWFnbmV0")
            || candidate.starts_with("aHR0cD")
            || candidate.starts_with("aHR0cHM")
        {
            if let Some(decoded) = decode_candidate(candidate) {
                return Some(if decoded.starts_with("magnet:") {
                    decoded.replace("&amp;", "&")
                } else {
                    decoded
                });
            }
        }
    }
    None
}

fn unescape_magnet(raw: &str) -> String {
    let end = ["&quot;", "&#34;", "&#39;", "&lt;", "&gt;"]
        .iter()
        .filter_map(|e| raw.find(e))
        .min()
        .unwrap_or(raw.len());
    raw[..end].replace("&amp;", "&")
}

fn on_seedhub(url: &url::Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("sidhub.cc")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

fn link_from_link_start(body: &str) -> Option<String> {
    if let Some(m) = re!(r#"magnet:[^\s"'<>]+"#).find(body) {
        return Some(unescape_magnet(m.as_str()));
    }
    if let Some(found) = base64_link(body) {
        return Some(found);
    }
    re!(r"(?i)(https?://(?:pan\.quark\.cn|pan\.baidu\.com|aliyun\.com|aliyundrive\.com|pan\.xunlei\.com|drive\.uc\.cn)/s/[a-zA-Z0-9]+)").captures(body).map(|c| c[1].to_string())
}

fn link_from_scripts(html: &str) -> Option<String> {
    let doc = Html::parse_document(html);
    for script in doc.select(&sel("script")) {
        let text = text_of(&script);
        if let Some(m) = re!(r#"magnet:[^\s"'<>]+"#).find(&text) {
            return Some(m.as_str().replace("&amp;", "&"));
        }
        if let Some(c) = re!(r#"(?i)var panLink\s*=\s*["'](https?://[^"']+)["']"#)
            .captures(&text)
            .or_else(|| re!(r#"(?i)panLink\s*=\s*["'](https?://[^"']+)["']"#).captures(&text))
        {
            return Some(c[1].to_string());
        }
        if let Some(found) = base64_link(&text) {
            return Some(found);
        }
    }
    None
}

type CaptureLink =
    Arc<dyn Fn(String) -> BoxFuture<'static, CrawlResult<Option<String>>> + Send + Sync>;

fn magnet_request(engine: &Shared) -> super::runtime::Transport {
    let engine = engine.clone();
    Arc::new(move |req, signal| {
        let engine = engine.clone();
        async move {
            let parsed = url::Url::parse(&req.full_url())
                .map_err(|_| CrawlError::new("Invalid SeedHub URL"))?;

            let client = engine
                .net
                .source_client_no_redirects(&parsed, SOURCE, None, false)
                .await
                .map_err(CrawlError::new)?;
            http::send_with(&client, req, parsed, signal.as_ref()).await
        }
        .boxed()
    })
}

pub(super) fn resolution_page_error(body: &str) -> Option<CrawlError> {
    if re!(r"(?i)(?-u:\b)error\s+1015(?-u:\b)").is_match(body) {
        Some(
            CrawlError::new("SeedHub rate-limited this request; try again later.")
                .status(429)
                .rate_limited(),
        )
    } else if waf::looks_like_waf_html(body)
        || re!(r"(?i)<title>\s*just a moment[^<]*</title>").is_match(body)
    {
        Some(
            CrawlError::new("SeedHub is blocked by a Cloudflare challenge. Try again later.")
                .status(403)
                .code("TBOT_SOURCE_BLOCKED"),
        )
    } else {
        None
    }
}

fn resolution_cooldown(limiter: &Mutex<Limiter>, err: &CrawlError) {
    let wait = err
        .retry_after
        .as_deref()
        .and_then(|s| {
            s.parse::<i64>()
                .ok()
                .map(|n| n.saturating_mul(1000))
                .or_else(|| {
                    crate::engine::search::util::parse_date(s)
                        .map(|until| until.saturating_sub(now_ms()))
                })
        })
        .filter(|ms| *ms > 0)
        .unwrap_or(60_000);
    let mut state = limiter.lock();
    state.cooldown_until = state.cooldown_until.max(now_ms().saturating_add(wait));
}

pub async fn resolve_magnet(
    engine: &Shared,
    link_url: &str,
    log: Option<&Log>,
) -> CrawlResult<String> {
    if !verified_session()
        && waf::is_waf_cooldown(SOURCE, &|message| {
            if let Some(log) = log {
                log(message);
            }
        })
    {
        return Err(CrawlError::new(
            "SeedHub is temporarily blocked by Cloudflare. Try again in a minute.",
        )
        .status(403));
    }
    let capture: CaptureLink = {
        let engine = engine.clone();
        Arc::new(move |url| {
            let engine = engine.clone();
            async move { browser::seedhub_capture_link(&engine, &url).await }.boxed()
        })
    };
    let result = resolve_with(
        link_url,
        log,
        LIMITER.clone(),
        magnet_request(engine),
        capture,
    )
    .await;
    if let (Err(err), Some(log)) = (&result, log) {
        if !err.code_is("TBOT_CANCELLED") {
            log(&format!("SeedHub resolution failed: {}", err.message));
        }
    }
    result
}

async fn resolve_with(
    link_url: &str,
    log: Option<&Log>,
    limiter: Arc<Mutex<Limiter>>,
    request: super::runtime::Transport,
    capture: CaptureLink,
) -> CrawlResult<String> {
    let say = |m: &str| {
        if let Some(log) = log {
            log(m);
        }
    };
    let mut url = if link_url.starts_with('/') {
        format!("https://sidhub.cc{link_url}")
    } else if !link_url.starts_with("http") {
        format!("https://sidhub.cc/link_start/{link_url}")
    } else {
        link_url.to_string()
    };
    if !url::Url::parse(&url).ok().is_some_and(|u| on_seedhub(&u)) {
        return Err(CrawlError::new("Invalid SeedHub URL"));
    }
    let slot = acquire_on(limiter.clone(), Some(search_now() + 8_000)).await?;
    if verified_session() && url.contains("/link_start/") {
        let result = capture(url).await;
        if let Err(err) = &result {
            if is_rate_limit_error(err) {
                resolution_cooldown(&limiter, err);
            }
        }
        return result?.ok_or_else(|| {
            CrawlError::new("SeedHub did not provide a magnet link.").code("TBOT_MISSING_LINK")
        });
    }
    let result: CrawlResult<Option<String>> = async {
        let deadline = search_now() + 8_000;
        for hop in 0..6 {
            if hop != 0 {
                slot.next_request(Some(deadline)).await?;
            }
            let parsed =
                url::Url::parse(&url).map_err(|_| CrawlError::new("Invalid SeedHub URL"))?;
            let timeout = clamp_to_deadline(8_000, deadline, search_now());
            if timeout <= 0 {
                return Err(CrawlError::new("SeedHub HTTP request timed out.").code("ETIMEDOUT"));
            }
            let resp = request(
                Req::get(url.clone())
                    .header("User-Agent", UA)
                    .timeout(timeout as u64)
                    .text()
                    .any_status(),
                None,
            )
            .await?;
            if (300..400).contains(&resp.status) {
                let Some(location) = resp.header("location") else {
                    return Ok(None);
                };
                if location.starts_with("magnet:") {
                    return Ok(Some(location));
                }
                let next = parsed
                    .join(&location)
                    .map_err(|_| CrawlError::new("Invalid redirect"))?;
                if !on_seedhub(&next) {
                    say("SeedHub redirected to another site; not following it.");
                    return Err(CrawlError::new(
                        "SeedHub redirected to another site; resolution stopped.",
                    ));
                }
                url = next.to_string();
                continue;
            }
            let body = resp.text();
            if resp.status == 429 {
                let mut err =
                    CrawlError::new("SeedHub rate-limited this request; try again later.")
                        .status(429)
                        .rate_limited();
                err.retry_after = resp.header("retry-after");
                return Err(err);
            }
            if let Some(err) = resolution_page_error(&body) {
                return Err(err);
            }
            if resp.status == 403 {
                return Err(
                    CrawlError::new("SeedHub refused the HTTP request (HTTP 403).")
                        .status(403)
                        .code("TBOT_SOURCE_BLOCKED"),
                );
            }
            if !(200..300).contains(&resp.status) {
                return Err(
                    CrawlError::new(format!("SeedHub returned HTTP {}.", resp.status))
                        .status(resp.status),
                );
            }
            if (200..300).contains(&resp.status) && url.contains("/link_start") {
                if let Some(found) = link_from_link_start(&body) {
                    return Ok(Some(found));
                }
            }
            return Ok(link_from_scripts(&body));
        }
        Err(CrawlError::new("SeedHub exceeded its redirect limit."))
    }
    .await;

    match result {
        Ok(Some(found)) => return Ok(found),
        Err(err) if err.rate_limited => {
            resolution_cooldown(&limiter, &err);
            return Err(err);
        }
        Err(err)
            if err.code_is("TBOT_SOURCE_BLOCKED")
                || err.code_is("ETIMEDOUT")
                || (!err.has_response && err.code_is("ECONNABORTED")) =>
        {
            say(&format!(
                "SeedHub HTTP resolution: {}; trying the browser once.",
                err.message
            ));
        }
        Err(err) => return Err(err),
        Ok(None) => {}
    }
    slot.next_request(Some(search_now() + 8_000)).await?;
    let result = capture(url).await.and_then(|found| {
        found.ok_or_else(|| {
            CrawlError::new("SeedHub did not provide a magnet link.").code("TBOT_MISSING_LINK")
        })
    });
    if let Err(err) = &result {
        if is_rate_limit_error(err) {
            resolution_cooldown(&limiter, err);
        }
        if !err.code_is("TBOT_CANCELLED") {
            say(&format!("SeedHub browser resolution: {}", err.message));
        }
    } else {
        say("SeedHub magnet resolved through the browser.");
    }
    result
}

#[test]
fn seedhub_rejects_unknown_pages() {
    assert!(validated_listing("<title>Internal error</title>").is_err());
    assert!(validated_listing("<p>暂无搜索结果</p>").unwrap().is_empty());
}
#[test]
fn seedhub_listing_and_detail_markup() {
    let cards = collect_movie_cards(
        r#"
        <a href="/movies/42/" title="Test"></a>
        <a href="https://sidhub.cc/movies/42/">Test</a>
        <a href="https://sidhub.cc.fake/movies/3/">Other</a>
        <a href="http://sidhub.cc/movies/4/">Insecure</a>"#,
    );
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["url"], "https://sidhub.cc/movies/42/");
    let (rows, incomplete) = parse_detail(
        r#"<li><a href="/link_start/?seed_id=42&amp;movie_title=测试的磁力"
        title="Test File">Test...</a> / <code class="size">1.5GB</code></li>"#,
        "Test",
    )
    .unwrap();
    assert!(!incomplete);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["title"], "Test File");
    assert_eq!(rows[0]["size_bytes"], 1610612736);
    assert!(rows[0]["magnet_link"]
        .as_str()
        .unwrap()
        .starts_with("pending:seedhub:42:"));
}

#[test]
fn seedhub_short_tabs_retain_valid_rows_without_becoming_complete() {
    let tab = r#"<a class="seed-tab">Other</a><a class="seed-tab">磁力（ 2 ）</a>"#;
    assert!(parse_detail(tab, "Test")
        .unwrap_err()
        .code_is("TBOT_LAYOUT"));
    let part = format!(
        r#"{tab}<li><a href="/link_start/?seed_id=42&amp;type=magnet" title="Test">Test</a><code class="size">1.5GB</code></li>"#
    );
    let (rows, incomplete) = parse_detail(&part, "Test").unwrap();
    assert_eq!(rows.len(), 1);
    assert!(incomplete);
    let (rows, incomplete) = parse_detail(&tab.replace("2", "0"), "Test").unwrap();
    assert!(rows.is_empty() && !incomplete);
}

#[tokio::test]
async fn seedhub_bridge_replay() {
    use crate::engine::fixture;
    let _bridge = crate::web::BRIDGE.lock().await;
    // CI stays offline. An optional capture can still exercise newer markup locally.
    let input = match std::env::var_os("SEEDHUB_REPLAY") {
        Some(path) => std::fs::read_to_string(path).unwrap(),
        None => r#"<a href="/movies/42/" title="Test">Test</a>
            <li><a href="/link_start/?seed_id=42&amp;movie_title=Test磁力" title="Test.1080p.mkv">Test</a><code class="size">1.5GB</code></li>
            <li><a href="/link_start/?seed_id=43&amp;movie_title=Test磁力" title="Test.2160p.mkv">Test</a><code class="size">2.5GB</code></li>"#.into(),
    };
    let (listing, detail) = input.split_once('\n').unwrap();
    let card = collect_movie_cards(listing);
    assert_eq!(card.len(), 1);
    let expected = detail.matches("class=\"size\"").count();
    assert!(expected > 0);
    let engine = fixture::engine().await;
    crate::web::use_session("SeedHub");
    let log: Log = Arc::new(|line| eprintln!("{line}"));
    let driver = async {
        for (kind, html) in [("page", listing), ("tabs", detail)] {
            let job: Value = loop {
                if let Some(data) = crate::web::next() {
                    break serde_json::from_str(&data).unwrap();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            assert_eq!(job["kind"], kind);
            if kind == "page" {
                assert_eq!(job["url"], "https://sidhub.cc/s/Test/");
            } else {
                assert_eq!(job["url"], card[0]["url"]);
            }
            crate::web::finish(job["id"].as_u64().unwrap(), html.to_string());
        }
    };
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        let (result, _) = tokio::join!(
            search(&engine, "Test", &log, Arc::default(), None, None),
            driver
        );
        result
    })
    .await
    .expect("expected mobile browser jobs");
    let total = engine
        .db
        .get(
            "SELECT COUNT(*) AS n FROM torrents WHERE source = 'SeedHub'",
            vec![],
        )
        .await
        .unwrap()
        .unwrap();
    fixture::close(engine).await;
    assert_eq!(result.unwrap(), expected);
    assert_eq!(total["n"], expected);
}
