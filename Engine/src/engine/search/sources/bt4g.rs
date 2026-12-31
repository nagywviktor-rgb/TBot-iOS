use super::runtime::row_of;
use crate::engine::search::crawl_utils::{guess_category, parse_size_to_bytes};
use crate::engine::search::http::{self, Req, CRAWLER_UA};
use crate::engine::search::library::write::save_torrents;
use crate::engine::search::task::{throw_if_cancelled, CrawlError, CrawlResult};
use crate::engine::search::util::{format_bytes, iso, parse_date, squash, Row};
use crate::engine::search::{Log, ReportFn};
use crate::engine::Shared;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

pub const SOURCE: &str = "BT4G";
const BASE: &str = "https://bt4gprx.com/search";
const TIMEOUT_MS: u64 = 8_000;
const LISTING_NOTE: &str = "BT4G shows up to 15 results per search, biggest first.";

pub(crate) fn queries(title: &str, category: &str, listing: &Value) -> Vec<String> {
    let title = squash(title);
    if title.chars().count() < 2 || crate::engine::search::util::has_cjk(&title) {
        return vec![];
    }
    let meta = &listing["exactPickMeta"];
    let tv = meta["mediaType"] == "tv" || category == "TV Shows";
    let year = meta["year"]
        .as_str()
        .map(str::to_string)
        .or_else(|| meta["year"].as_i64().map(|y| y.to_string()))
        .filter(|y| crate::re!(r"^(19|20)[0-9]{2}$").is_match(y))
        .or_else(|| {
            crate::re!(r"\(((?:19|20)[0-9]{2})\)\s*$")
                .captures(listing["query"].as_str().unwrap_or(""))
                .map(|c| c[1].to_string())
        });
    let qualified = if tv {
        if crate::re!(r"(?i)(?:\b|_)s[0-9]{1,2}(?:e[0-9]+|\b|_)|\bseason[ ._-]*[0-9]+")
            .is_match(&title)
        {
            title.clone()
        } else {
            format!("{title} S01")
        }
    } else if let Some(year) = year {
        if title.ends_with(&year) {
            title.clone()
        } else {
            format!("{title} {year}")
        }
    } else {
        title.clone()
    };
    if qualified == title {
        vec![title]
    } else {
        vec![qualified, title]
    }
}

#[derive(Deserialize)]
struct Feed {
    channel: Channel,
}
#[derive(Deserialize)]
struct Channel {
    #[serde(default)]
    item: Vec<Item>,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Item {
    title: String,
    link: String,
    description: String,
    #[serde(rename = "pubDate", default)]
    published: String,
}
fn invalid() -> CrawlError {
    CrawlError::new("BT4G returned an invalid RSS search response.")
        .code("TBOT_INVALID_SOURCE_BODY")
}

fn parse(body: &str) -> CrawlResult<(Vec<Row>, usize)> {
    let mut reader = quick_xml::Reader::from_str(body);
    loop {
        match reader.read_event().map_err(|_| invalid())? {
            quick_xml::events::Event::Start(e) if e.name().as_ref() == "rss" => break,
            quick_xml::events::Event::Decl(_) | quick_xml::events::Event::Comment(_) => (),
            quick_xml::events::Event::Text(t) if t.as_ref().trim().is_empty() => (),
            _ => return Err(invalid()),
        }
    }
    let feed: Feed = quick_xml::de::from_str(body).map_err(|_| invalid())?;
    let mut rows = Vec::new();
    let received = feed.channel.item.len();
    for item in feed.channel.item {
        if let Ok(row) = parse_item(item) {
            rows.push(row);
        }
    }
    if received > 0 && rows.is_empty() {
        return Err(invalid());
    }
    let rejected = received - rows.len();
    Ok((rows, rejected))
}

fn parse_item(item: Item) -> CrawlResult<Row> {
    let title = squash(&item.title);
    let parts: Vec<&str> = crate::re!(r"(?i)<br\s*/?>")
        .split(&item.description)
        .collect();
    let size = parts
        .get(1)
        .map(|s| s.trim())
        .filter(|s| crate::re!(r"(?i)^[0-9]+(?:\.[0-9]+)?\s*[KMGT]i?B$").is_match(s))
        .map(parse_size_to_bytes)
        .filter(|s| *s > 0)
        .ok_or_else(invalid)?;
    let url = url::Url::parse(&item.link).map_err(|_| invalid())?;
    if url.scheme() != "magnet" || title.is_empty() {
        return Err(invalid());
    }
    let hashes: Vec<String> = url
        .query_pairs()
        .filter(|(k, _)| k == "xt")
        .map(|(_, v)| v.into_owned())
        .collect();
    if hashes.len() != 1 {
        return Err(invalid());
    }
    let hash = crate::re!(r"(?i)^urn:btih:([a-f0-9]{40})$")
        .captures(&hashes[0])
        .map(|c| c[1].to_lowercase())
        .ok_or_else(invalid)?;
    if !parts
        .get(3)
        .is_some_and(|h| h.trim().eq_ignore_ascii_case(&hash))
    {
        return Err(invalid());
    }
    Ok(row_of(json!({
        "title": title, "info_hash": hash, "magnet_link": item.link,
        "size_bytes": size, "size_text": format_bytes(size as f64),
        "category": guess_category(&title), "source": SOURCE,

        "seeders": 0, "leechers": 0,
        "published_date": parse_date(&item.published).map(iso),
    })))
}

fn endpoint(engine: &Shared) -> String {
    let _ = engine;
    BASE.into()
}
async fn fetch(engine: &Shared, query: &str) -> CrawlResult<(Vec<Row>, usize)> {
    let req = Req::get(endpoint(engine))
        .query("q", query)
        .query("orderby", "size")
        .query("page", "rss")
        .header("User-Agent", CRAWLER_UA)
        .header("Accept", "application/rss+xml, application/xml, text/xml")
        .text()
        .timeout(TIMEOUT_MS);
    let response = http::send(engine, Some(SOURCE), req, None).await?;
    super::runtime::blocking(move || parse(&response.text())).await
}

pub async fn search(
    engine: &Shared,
    title: &str,
    category: &str,
    listing: &Value,
    log: &Log,
    report: Option<ReportFn>,
) -> CrawlResult<usize> {
    let queries = queries(title, category, listing);
    if queries.is_empty() {
        return Ok(0);
    }
    log(&format!(
        "BT4G: searching {} English RSS listings (size).",
        queries.len()
    ));
    throw_if_cancelled()?;
    let requested = queries.len();
    let answers = futures::future::join_all(queries.iter().map(|q| fetch(engine, q))).await;
    throw_if_cancelled()?;
    let mut errors = Vec::new();
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    let mut fetched = 0;
    let mut capped = false;
    let mut rejected = 0;
    for answer in answers {
        match answer {
            Ok((items, invalid)) => {
                rejected += invalid;
                fetched += 1;

                capped |= items.len() >= 15;
                for row in items {
                    if seen.insert(row["info_hash"].clone()) {
                        rows.push(row);
                    }
                }
            }
            Err(err) => {
                log(&format!("BT4G listing failed: {}", err.message));
                errors.push(err);
            }
        }
    }
    if let Some(report) = report {
        report(
            json!({"pagesRequested":requested,"pagesFetched":fetched,"listingLimit":capped,
            "partial":!errors.is_empty()||rejected>0||capped,"rejected":rejected,
            "reason":if !errors.is_empty() { "A BT4G query failed; results from answered queries were kept." }
                else if rejected>0 {"Some BT4G releases were malformed."}else if capped { LISTING_NOTE } else { "" }}),
        );
    }
    let limit = errors
        .iter()
        .position(crate::engine::search::scheduler::is_rate_limit_error);
    if fetched == 0 {
        return Err(errors.remove(limit.unwrap_or(0)));
    }
    throw_if_cancelled()?;
    let saved = save_torrents(engine, rows).await.map_err(CrawlError::new)?;
    log(&format!("BT4G: saved {saved} results."));

    if let Some(i) = limit {
        return Err(errors.remove(i));
    }
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_release_does_not_destroy_feed() {
        let h = "a".repeat(40);
        let body=format!("<rss><channel><item><title>bad</title></item><item><title>Good</title><link>magnet:?xt=urn:btih:{h}</link><description><![CDATA[test<br>1 GB<br>other<br>{h}]]></description><pubDate>invalid</pubDate></item></channel></rss>");
        let (rows, rejected) = parse(&body).unwrap();
        assert_eq!((rows.len(), rejected), (1, 1));
        assert!(rows[0]["published_date"].is_null());
        assert!(parse("<html>error</html>").is_err());
        assert!(parse("<rss><channel><item/></channel></rss>").is_err());
        assert!(parse("<rss><channel></channel></rss>")
            .unwrap()
            .0
            .is_empty());
    }
}
