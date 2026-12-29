use super::indexers::selector;
use super::knaben::source_meta;
use super::runtime::row_of;
use crate::engine::search::crawl_utils::{
    dedupe_torrent_rows, guess_category, parse_size_to_bytes,
};
use crate::engine::search::http::{self, axios_config_headers, Req};
use crate::engine::search::library::write::save_torrents;
use crate::engine::search::task::{delay, throw_if_cancelled, CrawlError, CrawlResult};
use crate::engine::search::util::{
    encode_uri_component, format_bytes, iso_now, parse_int, squash, Row,
};
use crate::engine::search::{Log, ReportFn};
use crate::engine::Shared;
use futures::stream::{FuturesUnordered, StreamExt};
use once_cell::sync::Lazy;
use scraper::{ElementRef, Html, Selector};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::{Duration, Instant};

const SOURCE: &str = "LimeTorrents";
const BASE: &str = "https://www.limetorrents.fun";

static ROWS: Lazy<Selector> = Lazy::new(|| selector("table.table2 tr"));
static TITLE_LINK: Lazy<Selector> = Lazy::new(|| selector(r#"a[href*="-torrent-"]"#));
static TORRENT_LINK: Lazy<Selector> =
    Lazy::new(|| selector(r#"a[href*="itorrents.net/torrent/"]"#));
static TD_NORMAL: Lazy<Selector> = Lazy::new(|| selector("td.tdnormal"));
static TD_SEED: Lazy<Selector> = Lazy::new(|| selector("td.tdseed"));
static TD_LEECH: Lazy<Selector> = Lazy::new(|| selector("td.tdleech"));

fn texts(row: &ElementRef, sel: &Selector) -> String {
    row.select(sel).flat_map(|e| e.text()).collect()
}

pub fn origin(engine: &Shared) -> String {
    base(engine)
}

fn base(engine: &Shared) -> String {
    #[cfg(any())]
    if let Some(url) = engine.config.raw("TBOT_TEST_LIMETORRENTS_BASE") {
        return url;
    }
    let _ = engine;
    BASE.to_string()
}

#[derive(Clone)]
struct Item {
    title: String,
    hash: String,
    size_bytes: i64,
    size_text: String,
    seeders: i64,
    leechers: i64,
    seed_text: String,
    leech_text: String,
}

fn count(text: &str) -> i64 {
    let text = if text.is_empty() { "0" } else { text };
    parse_int(&text.replace(',', "")).unwrap_or(0)
}

fn parse_document(document: &Html, items: &mut Vec<Item>) {
    for row in document.select(&ROWS) {
        let title = row
            .select(&TITLE_LINK)
            .next()
            .map(|a| squash(&a.text().collect::<String>()))
            .unwrap_or_default();
        if title.is_empty() || title.encode_utf16().count() < 3 {
            continue;
        }
        let torrent_href = row
            .select(&TORRENT_LINK)
            .next()
            .and_then(|a| a.value().attr("href"))
            .unwrap_or("");
        let Some(hash) = crate::re!(r"(?i)/([a-f0-9]{40})\.torrent")
            .captures(torrent_href)
            .map(|m| m[1].to_lowercase())
        else {
            continue;
        };

        let (mut size_text, mut size_bytes) = (String::new(), 0);
        for cell in row.select(&TD_NORMAL) {
            let t = cell.text().collect::<String>().trim().to_string();
            let b = parse_size_to_bytes(&t);
            if b > 0 {
                size_text = t;
                size_bytes = b;
                break;
            }
        }

        let seed_text = texts(&row, &TD_SEED);
        let leech_text = texts(&row, &TD_LEECH);
        if size_bytes == 0 {
            continue;
        }
        items.push(Item {
            title,
            hash,
            size_bytes,
            size_text,
            seeders: count(&seed_text),
            leechers: count(&leech_text),
            seed_text,
            leech_text,
        });
    }
}

async fn fetch_page(engine: &Shared, page: u32, slug: &str) -> CrawlResult<Vec<Item>> {
    let url = format!(
        "{}/search/all/{}/size/{page}/",
        base(engine),
        encode_uri_component(slug)
    );

    if crate::web::uses_session(SOURCE) {
        let html = crate::web::render(&url, 12000, "lime")
            .await
            .map_err(CrawlError::new)?;
        return super::runtime::blocking(move || parse_response(Value::String(html))).await;
    }
    let req = Req::get(url).headers(axios_config_headers()).timeout(10000);
    http::hedged(
        std::time::Duration::from_millis(3500),
        std::time::Duration::from_secs(10),
        |left, backup| {
            let req = req.clone().timeout(left.as_millis() as u64);
            async move {
                let res = http::send_copy(engine, Some(SOURCE), req, None, backup).await?;
                super::runtime::blocking(move || parse_response(res.data())).await
            }
        },
    )
    .await
}

fn parse_response(data: Value) -> CrawlResult<Vec<Item>> {
    match data {
        Value::String(html) => {
            if super::runtime::is_challenge(&html) {
                return Err(
                    CrawlError::new("LimeTorrents returned an anti-bot challenge.")
                        .code("TBOT_INVALID_SOURCE_BODY"),
                );
            }
            let document = Html::parse_document(&html);
            let has_table = document.select(&selector("table.table2")).next().is_some();
            if !has_table
                && !crate::re!(r"(?i)no (?:torrents|results|matches) (?:were )?found")
                    .is_match(&html)
            {
                return Err(
                    CrawlError::new("LimeTorrents returned an unrecognized search page.")
                        .code("TBOT_INVALID_SOURCE_BODY"),
                );
            }
            let mut items = Vec::new();
            parse_document(&document, &mut items);
            Ok(items)
        }
        _ => Err(CrawlError::new("LimeTorrents returned an invalid page.")
            .code("TBOT_INVALID_SOURCE_BODY")),
    }
}

pub async fn search(
    engine: &Shared,
    keyword: &str,
    log: &Log,
    report: Option<ReportFn>,
) -> CrawlResult<usize> {
    log(&format!("Querying LimeTorrents for \"{keyword}\"..."));
    let result = run(engine, keyword, log, report).await;
    if let Err(err) = &result {
        log(&format!(
            "LimeTorrents on-demand search failed: {}",
            err.message
        ));
    }
    result
}

#[derive(Default)]
struct EarlySave {
    pages: usize,
    rows: usize,
    smallest: Option<i64>,
    hashes: HashSet<String>,
    saved: usize,
}

impl EarlySave {
    async fn advance(
        &mut self,
        engine: &Shared,
        parsed: &[Option<Vec<Item>>],
        log: &Log,
    ) -> CrawlResult<()> {
        while let Some(Some(items)) = parsed.get(self.pages) {
            let largest = items.iter().map(|item| item.size_bytes).max();
            if self.rows + items.len() > 100
                || matches!((self.smallest, largest), (Some(floor), Some(top)) if top > floor)
            {
                return Ok(());
            }
            throw_if_cancelled()?;
            self.pages += 1;
            self.rows += items.len();
            self.smallest = items
                .iter()
                .map(|item| item.size_bytes)
                .chain(self.smallest)
                .min();
            let mut page = items.clone();
            page.sort_by_key(|item| std::cmp::Reverse(item.size_bytes));
            let rows: Vec<Row> = build_rows(page)
                .await
                .into_iter()
                .filter(|row| self.hashes.insert(hash_of(row)))
                .collect();
            if rows.is_empty() {
                continue;
            }
            log(&format!(
                "LimeTorrents: page {} saved early with {} results.",
                self.pages,
                rows.len()
            ));
            self.saved += save_torrents(engine, rows).await.map_err(CrawlError::new)?;
        }
        Ok(())
    }
}

fn hash_of(row: &Row) -> String {
    row.get("info_hash")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

async fn build_rows(items: Vec<Item>) -> Vec<Row> {
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        let size_text = if !item.size_text.is_empty() {
            item.size_text.clone()
        } else {
            format_bytes(item.size_bytes as f64)
        };
        let mut row = row_of(json!({
            "title": item.title,
            "info_hash": item.hash,
            "magnet_link": format!("magnet:?xt=urn:btih:{}&dn={}", item.hash, encode_uri_component(&item.title)),
            "size_bytes": item.size_bytes,
            "size_text": size_text,
            "seeders": item.seeders,
            "leechers": item.leechers,
            "category": guess_category(&item.title),
            "source": SOURCE,
            "published_date": iso_now(),
        }));
        if let Some(meta) = source_meta(
            SOURCE,
            Value::String(item.seed_text),
            Value::String(item.leech_text),
        )
        .await
        {
            row.insert("resource_meta".into(), meta);
        }
        rows.push(row);
    }
    dedupe_torrent_rows(rows)
}

fn retry_delay_ms(elapsed: Duration) -> u64 {
    400u128.saturating_sub(elapsed.as_millis()) as u64
}

async fn run(
    engine: &Shared,
    keyword: &str,
    log: &Log,
    report: Option<ReportFn>,
) -> CrawlResult<usize> {
    let slug = crate::re!(r"\s+")
        .replace_all(keyword.trim(), "-")
        .into_owned();
    let slug = slug.as_str();

    let mut pages: Vec<Option<CrawlResult<()>>> = vec![None, None, None];
    let mut parsed: Vec<Option<Vec<Item>>> = vec![None, None, None];
    let mut early = EarlySave::default();
    let mut retry = Vec::new();
    let mut last_failure = Instant::now();
    let mut pending: FuturesUnordered<_> = (1..=3usize)
        .map(|page| async move { (page, fetch_page(engine, page as u32, slug).await) })
        .collect();
    while let Some((page, result)) = pending.next().await {
        if result
            .as_ref()
            .is_err_and(crate::engine::search::scheduler::is_retryable_error)
        {
            retry.push(page);
            last_failure = Instant::now();
        }
        accept(page, result, &mut pages, &mut parsed);
        early.advance(engine, &parsed, log).await?;
    }
    drop(pending);
    throw_if_cancelled()?;

    let answered = || pages.iter().flatten();
    if answered().any(Result::is_ok)
        && !answered().any(|p| {
            p.as_ref()
                .is_err_and(crate::engine::search::scheduler::is_rate_limit_error)
        })
    {
        if !retry.is_empty() {
            retry.sort_unstable();
            log(&format!(
                "LimeTorrents: retrying {} failed pages once; retaining completed pages.",
                retry.len()
            ));
            let wait = retry_delay_ms(last_failure.elapsed());
            if wait > 0 {
                delay(wait).await?;
            }
            throw_if_cancelled()?;
            let mut retried: FuturesUnordered<_> = retry
                .into_iter()
                .map(|page| async move { (page, fetch_page(engine, page as u32, slug).await) })
                .collect();
            while let Some((page, result)) = retried.next().await {
                accept(page, result, &mut pages, &mut parsed);
                early.advance(engine, &parsed, log).await?;
            }
            drop(retried);
            throw_if_cancelled()?;
        }
    }
    let mut failures = Vec::new();
    let mut failed_pages = Vec::new();
    for (index, page) in pages.into_iter().enumerate() {
        if let Some(Err(err)) = page {
            log(&format!(
                "LimeTorrents: page {} failed: {}",
                index + 1,
                err.message
            ));
            failed_pages
                .push(json!({ "page": index + 1, "message": err.message, "status": err.status }));
            failures.push(err);
        }
    }
    let rate_limit = failures
        .iter()
        .find(|e| e.status == Some(429) || e.rate_limited)
        .cloned();
    let reason = if failures.is_empty() {
        String::new()
    } else {
        format!(
            "{} of 3 pages failed{}.",
            failures.len(),
            if rate_limit.is_some() {
                " (rate limited)"
            } else {
                ""
            }
        )
    };
    let coverage = json!({
        "pagesFetched": 3 - failures.len(),
        "pagesRequested": 3,
        "partial": !failures.is_empty(),
        "reason": reason,
        "failedPages": failed_pages,
    });
    if let Some(report) = &report {
        report(coverage);
    }
    if failures.len() == 3 {
        return Err(rate_limit.unwrap_or_else(|| failures.swap_remove(0)));
    }

    let mut items: Vec<Item> = parsed.into_iter().flatten().flatten().collect();

    items.sort_by_key(|item| std::cmp::Reverse(item.size_bytes));
    items.truncate(100);

    let rows = build_rows(items).await;
    log(&format!(
        "LimeTorrents search: Found {} unique results. Saving...",
        rows.len()
    ));
    let finals: HashSet<String> = rows.iter().map(hash_of).collect();
    let moved = early
        .hashes
        .iter()
        .filter(|hash| !finals.contains(*hash))
        .count();
    if moved > 0 {
        log(&format!("LimeTorrents: {moved} early results fell outside the final top 100; the site's size order changed between pages."));
    }
    let rest: Vec<Row> = rows
        .into_iter()
        .filter(|row| !early.hashes.contains(&hash_of(row)))
        .collect();
    let saved = early.saved
        + if rest.is_empty() {
            0
        } else {
            save_torrents(engine, rest).await.map_err(CrawlError::new)?
        };

    if let Some(rate_limit) = rate_limit {
        return Err(rate_limit);
    }
    Ok(saved)
}

fn accept(
    page: usize,
    result: CrawlResult<Vec<Item>>,
    pages: &mut [Option<CrawlResult<()>>],
    parsed: &mut [Option<Vec<Item>>],
) {
    pages[page - 1] = Some(result.map(|items| {
        parsed[page - 1] = Some(items);
    }));
}
