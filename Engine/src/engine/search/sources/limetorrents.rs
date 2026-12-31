use super::indexers::selector;
use super::knaben::source_meta;
use super::runtime::row_of;
use crate::engine::search::crawl_utils::{
    dedupe_torrent_rows, guess_category, magnet_btih, parse_size_to_bytes,
};
use crate::engine::search::http::{self, axios_config_headers, Req};
use crate::engine::search::library::write::save_torrents;
use crate::engine::search::task::{delay, throw_if_cancelled, CrawlError, CrawlResult};
use crate::engine::search::util::{encode_uri_component, format_bytes, parse_int, squash, Row};
use crate::engine::search::{Log, ReportFn};
use crate::engine::Shared;
use once_cell::sync::Lazy;
use scraper::{ElementRef, Html, Selector};
use serde_json::{json, Value};
use std::collections::HashSet;

const SOURCE: &str = "LimeTorrents";
const BASE: &str = "https://www.limetorrents.fun";
const MAX_PAGES: usize = 3;

static BASE_URL: Lazy<url::Url> = Lazy::new(|| url::Url::parse(BASE).expect("static URL"));
static ROWS: Lazy<Selector> = Lazy::new(|| selector("table.table2 tr"));
static TITLE_LINK: Lazy<Selector> = Lazy::new(|| selector(r#"a[href*="-torrent-"]"#));
static TORRENT_LINK: Lazy<Selector> =
    Lazy::new(|| selector(r#"a[href*="itorrents.net/torrent/"]"#));
static MAGNET_LINK: Lazy<Selector> = Lazy::new(|| selector(r#"a[href^="magnet:?" i]"#));
static TD_NORMAL: Lazy<Selector> = Lazy::new(|| selector("td.tdnormal"));
static TD_SEED: Lazy<Selector> = Lazy::new(|| selector("td.tdseed"));
static TD_LEECH: Lazy<Selector> = Lazy::new(|| selector("td.tdleech"));
static PAGE_LINKS: Lazy<Selector> = Lazy::new(|| selector("a[href], link[rel=next][href]"));

fn texts(row: &ElementRef, sel: &Selector) -> String {
    row.select(sel).flat_map(|e| e.text()).collect()
}

pub fn origin(engine: &Shared) -> String {
    base(engine)
}

fn base(engine: &Shared) -> String {
    let _ = engine;
    BASE.to_string()
}

#[derive(Clone)]
struct Item {
    title: String,
    hash: String,
    magnet: Option<String>,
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
        if title.is_empty() {
            continue;
        }
        // The site may supply either type of link. Never join a title to a
        // conflicting hash from a different link in the same row.
        let file = row.select(&TORRENT_LINK).find_map(|a| {
            let url = BASE_URL.join(a.value().attr("href")?).ok()?;
            if !url
                .host_str()
                .is_some_and(|host| host == "itorrents.net" || host.ends_with(".itorrents.net"))
            {
                return None;
            }
            crate::re!(r"(?i)^/torrent/([a-f0-9]{40})\.torrent$")
                .captures(url.path())
                .map(|m| m[1].to_ascii_lowercase())
        });
        let supplied = row.select(&MAGNET_LINK).find_map(|a| {
            let href = a.value().attr("href")?;
            if href.len() > 16 * 1024 {
                return None;
            }
            magnet_btih(href).map(|hash| (hash, href.to_owned()))
        });
        let (hash, magnet) = match (file, supplied) {
            (Some(a), Some((b, _))) if a != b => continue,
            (_, Some((hash, link))) => (hash, Some(link)),
            (Some(hash), None) => (hash, None),
            (None, None) => continue,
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
            magnet,
            size_bytes,
            size_text,
            seeders: count(&seed_text),
            leechers: count(&leech_text),
            seed_text,
            leech_text,
        });
    }
}

#[derive(Clone)]
pub(crate) struct Page {
    items: Vec<Item>,
    through: usize,
}

// The last results page can be page one. Only take page numbers from the
// listing, never load a URL supplied by the document.
fn advertised_pages(document: &Html, current: usize, slug: &str) -> usize {
    let mut through = current;
    for link in document.select(&PAGE_LINKS) {
        let href = link.value().attr("href").unwrap_or_default().trim();
        let rel = link.value().attr("rel") == Some("next");
        let pager = link.ancestors().filter_map(ElementRef::wrap).any(|node| {
            node.value()
                .classes()
                .any(|c| matches!(c, "pagination" | "pager"))
        });
        let number = if href.starts_with('?') && (pager || rel) {
            url::form_urlencoded::parse(&href.as_bytes()[1..])
                .find(|(k, _)| k == "page")
                .and_then(|(_, v)| v.parse::<usize>().ok())
        } else if rel
            && href
                .trim_end_matches('/')
                .bytes()
                .all(|v| v.is_ascii_digit())
        {
            href.trim_end_matches('/').parse::<usize>().ok()
        } else {
            let Ok(url) = url::Url::parse(BASE).unwrap().join(href) else {
                continue;
            };
            if url.origin().ascii_serialization() != BASE {
                continue;
            }
            let Some(m) =
                crate::re!(r"(?i)^/search/all/([^/]+)/size/(\d+)/?$").captures(url.path())
            else {
                continue;
            };
            if !crate::engine::search::util::decode_uri_component(&m[1])
                .is_some_and(|s| s.eq_ignore_ascii_case(slug))
            {
                continue;
            }
            m[2].parse::<usize>().ok()
        };
        if let Some(page) = number {
            through = through.max(page);
        }
    }
    through.min(MAX_PAGES)
}

async fn fetch_page(engine: &Shared, page: usize, slug: &str) -> CrawlResult<Page> {
    let url = format!(
        "{}/search/all/{}/size/{page}/",
        base(engine),
        encode_uri_component(slug)
    );

    let slug = slug.to_owned();
    if crate::web::uses_session(SOURCE) {
        let html = crate::web::render_page(&url, 12_000, "lime").await?;
        return super::runtime::blocking(move || parse_response(Value::String(html), page, &slug))
            .await;
    }
    let req = Req::get(url).headers(axios_config_headers()).timeout(10000);
    http::hedged(
        std::time::Duration::from_millis(3500),
        std::time::Duration::from_secs(10),
        |left, backup| {
            let slug = slug.clone();
            let req = req.clone().timeout(left.as_millis() as u64);
            async move {
                let res = http::send_copy(engine, Some(SOURCE), req, None, backup).await?;
                super::runtime::blocking(move || parse_response(res.data(), page, &slug)).await
            }
        },
    )
    .await
}

fn parse_response(data: Value, page: usize, slug: &str) -> CrawlResult<Page> {
    match data {
        Value::String(html) => {
            if super::runtime::is_challenge(&html) {
                return Err(
                    CrawlError::new("LimeTorrents returned an anti-bot challenge.")
                        .code("TBOT_INVALID_SOURCE_BODY"),
                );
            }
            let document = Html::parse_document(&html);
            let empty =
                crate::re!(r"(?i)no (?:matching )?(?:torrents|results|matches) (?:were )?found")
                    .is_match(&document.root_element().text().collect::<String>());
            let mut items = Vec::new();
            parse_document(&document, &mut items);
            if items.is_empty() && !empty {
                return Err(CrawlError::new("Unrecognized LimeTorrents result layout.")
                    .code("TBOT_INVALID_SOURCE_BODY"));
            }
            let through = if items.is_empty() {
                page
            } else {
                advertised_pages(&document, page, slug)
            };
            Ok(Page { items, through })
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
            "magnet_link": item.magnet.unwrap_or_else(|| format!("magnet:?xt=urn:btih:{}&dn={}", item.hash, encode_uri_component(&item.title))),
            "size_bytes": item.size_bytes,
            "size_text": size_text,
            "seeders": item.seeders,
            "leechers": item.leechers,
            "category": guess_category(&item.title),
            "source": SOURCE,
            "published_date": null,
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

async fn load_page(engine: &Shared, page: usize, slug: &str, log: &Log) -> CrawlResult<Page> {
    throw_if_cancelled()?;
    let result = fetch_page(engine, page, slug).await;
    if result
        .as_ref()
        .is_err_and(crate::engine::search::scheduler::is_retryable_error)
    {
        log(&format!("LimeTorrents: retrying page {page} once."));
        delay(600).await?;
        throw_if_cancelled()?;
        return fetch_page(engine, page, slug).await;
    }
    result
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

    let checkpoints =
        crate::engine::search::library::write::current_context().map(|ctx| ctx.checkpoints.clone());
    let mut parsed = Vec::new();
    let mut early = EarlySave::default();
    let mut failed_pages = Vec::new();
    let mut through = 1;
    let mut rate_limit = None;
    // Request the first page before scheduling more work in the shared WebKit
    // queue. Some sites return HTTP 5xx for pages beyond the end of a listing.
    while parsed.len() < through {
        let page = parsed.len() + 1;
        let key = (slug.to_owned(), page);
        let cached = checkpoints
            .as_ref()
            .and_then(|pages| pages.lock().lime.get(&key).cloned());
        let result = match cached {
            Some(page) => Ok(page),
            None => load_page(engine, page, slug, log).await,
        };
        throw_if_cancelled()?;
        match result {
            Ok(listing) => {
                // A clean empty page is authoritative even when a stale pager
                // on the previous page advertised more results.
                through = if listing.items.is_empty() {
                    page
                } else {
                    listing.through.max(through)
                };
                if let Some(pages) = &checkpoints {
                    if listing.items.len() <= 100 && pages.lock().lime.len() < 12 {
                        pages.lock().lime.insert(key, listing.clone());
                    }
                }
                parsed.push(Some(listing.items));
                early.advance(engine, &parsed, log).await?;
            }
            Err(err) => {
                log(&format!(
                    "LimeTorrents: page {page} failed: {}",
                    err.message
                ));
                if page == 1 {
                    return Err(err);
                }
                failed_pages
                    .push(json!({ "page":page, "message":err.message, "status":err.status }));
                parsed.push(None);
                if crate::engine::search::scheduler::is_rate_limit_error(&err) {
                    rate_limit = Some(err);
                    break;
                }
                if err.status == Some(403)
                    || err.message.contains("verification")
                    || err.message.contains("challenge")
                {
                    break;
                }
            }
        }
    }
    let requested = parsed.len();
    let failed = failed_pages.len();
    if let Some(report) = &report {
        report(json!({
            "pagesFetched": requested - failed,
            "pagesRequested": requested,
            "partial": failed > 0,
            "reason": if failed == 0 { String::new() } else { format!("{failed} of {requested} pages failed.") },
            "failedPages": failed_pages,
        }));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn alternate_links_use_the_same_validated_identity() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let listing = |extra: &str| {
            let table = format!(
                r#"<table class="table2"><tr>
                <td><a href="/example-torrent-123.html">猫</a>
                <a href="magnet:?xt=urn:btih:{hash}&amp;dn=Example">link</a>{extra}</td>
                <td class="tdnormal">1 GB</td></tr></table>"#
            );
            parse_response(Value::String(table), 1, "example")
        };
        let rows = build_rows(listing("").unwrap().items).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["info_hash"], hash);
        assert_eq!(
            rows[0]["magnet_link"],
            format!("magnet:?xt=urn:btih:{hash}&dn=Example")
        );
        assert!(rows[0]["published_date"].is_null());
        let conflict = r#"<a href="https://itorrents.net/torrent/1111111111111111111111111111111111111111.torrent">other</a>"#;
        assert!(listing(conflict).is_err());
        assert!(listing(&conflict.replace(&"1".repeat(40), hash)).is_ok());
    }

    #[test]
    fn only_request_advertised_result_pages() {
        let table = r#"<table class="table2"><tr>
            <td><a href="/example-torrent-123.html">Example</a>
            <a href="https://itorrents.net/torrent/0123456789abcdef0123456789abcdef01234567.torrent">file</a></td>
            <td class="tdnormal">1 GB</td></tr></table>"#;
        for (links, expected) in [
            ("", 1),
            (r#"<a href="/search/all/unrelated/size/3/">3</a>"#, 1),
            (
                r#"<a rel="next" href="/search/all/example/date/2/">2</a>"#,
                1,
            ),
            (
                r#"<a href="https://example.net/search/all/example/size/3/">3</a>"#,
                1,
            ),
            (r#"<a href="/search/all/example/size/2/">2</a>"#, 2),
            (r#"<a href="/search/all/example/size/16/?q=1">Last</a>"#, 3),
            (
                r#"<div class="pagination"><a href="?page=2">2</a></div>"#,
                2,
            ),
            (r#"<a rel="next" href="2/">Next</a>"#, 2),
        ] {
            let listing =
                parse_response(Value::String(format!("{table}{links}")), 1, "example").unwrap();
            assert_eq!(listing.items.len(), 1);
            assert_eq!(listing.through, expected);
        }
        let empty = parse_response(json!("No results found"), 1, "example").unwrap();
        assert!(empty.items.is_empty());
        assert_eq!(empty.through, 1);
        assert!(parse_response(
            json!("<table class=table2><tr><td>Loading...</td></tr></table>"),
            1,
            "example"
        )
        .is_err());
        assert!(parse_response(json!("<title>Just a moment</title>"), 1, "example").is_err());
    }
}
