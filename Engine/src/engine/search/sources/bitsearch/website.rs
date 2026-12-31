use super::*;
use crate::engine::search::crawl_utils::parse_size_to_bytes;
use crate::engine::search::sources::indexers::{selector, text_of};
use scraper::{Html, Selector};

pub(super) fn eligible(err: &CrawlError) -> bool {
    !crate::engine::search::scheduler::is_rate_limit_error(err)
        && (err.code_is("TBOT_BITSEARCH_UNAVAILABLE")
            || err.status.is_some_and(|s| (500..600).contains(&s))
            || crate::engine::search::scheduler::is_timeout_error(err))
}

fn parse(html: &str) -> CrawlResult<(Vec<Value>, bool, bool)> {
    if crate::engine::search::sources::runtime::is_challenge(html) {
        return Err(CrawlError::new(
            "BitSearch website returned an anti-bot challenge",
        ));
    }
    let doc = Html::parse_document(html);
    let mut items = Vec::new();
    static CARDS: Lazy<Selector> = Lazy::new(|| selector(".torrent-result-card"));
    static TITLE_LINK: Lazy<Selector> = Lazy::new(|| selector("h3 a[href^='/torrent/']"));
    static MAGNETS: Lazy<Selector> = Lazy::new(|| selector("a[href^='magnet:']"));
    static SPANS: Lazy<Selector> = Lazy::new(|| selector(".torrent-result-meta > span"));
    let mut card_count = 0;
    for card in doc.select(&CARDS) {
        card_count += 1;
        let title = card
            .select(&TITLE_LINK)
            .next()
            .map(|e| text_of(&e))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let hash = card
            .select(&MAGNETS)
            .filter_map(|a| a.value().attr("href"))
            .find_map(crate::engine::search::crawl_utils::magnet_btih);
        let mut size: Option<i64> = None;
        let (mut seeders, mut leechers) = (Value::Null, Value::Null);
        for span in card.select(&SPANS) {
            let text = text_of(&span);
            let text = text.trim();
            if crate::re!(r"(?i)^\d[\d,]*(?:\.\d+)?\s*(?:[KMGT]i?B|B)$").is_match(text) {
                size = Some(parse_size_to_bytes(text));
            }
            if let Some(m) = crate::re!(r"(?i)^([\d,]+)\s+(seeders?|leechers?)$").captures(text) {
                let count = m[1]
                    .replace(',', "")
                    .parse::<u64>()
                    .ok()
                    .map(Value::from)
                    .unwrap_or(Value::Null);
                if m[2].to_ascii_lowercase().starts_with("seeder") {
                    seeders = count;
                } else {
                    leechers = count;
                }
            }
        }
        if let (Some(hash), Some(size)) =
            (hash.filter(|_| !title.is_empty()), size.filter(|v| *v > 0))
        {
            items.push(json!({ "infohash": hash, "title": title, "size": size, "seeders": seeders, "leechers": leechers }));
        }
    }
    let malformed = card_count != items.len();
    if malformed && items.is_empty() {
        return Err(CrawlError::new(
            "BitSearch website contains unrecognized release rows",
        ));
    }
    if items.is_empty()
        && !crate::re!(r"(?i)no (?:results|torrents) found|found\s+0\s+results")
            .is_match(&doc.root_element().text().collect::<String>())
    {
        return Err(CrawlError::new(
            "Unrecognized BitSearch website search layout",
        ));
    }
    let more = doc
        .select(&selector(".torrent-list-pagination a[href]"))
        .any(|a| {
            a.value()
                .attr("href")
                .and_then(|href| {
                    url::Url::parse("https://bitsearch.eu/search")
                        .ok()?
                        .join(href)
                        .ok()
                })
                .is_some_and(|u| {
                    u.query_pairs()
                        .any(|(k, v)| k == "page" && v.parse::<u64>().is_ok_and(|p| p > 1))
                })
        });
    Ok((items, more, malformed))
}

pub(super) async fn search(
    engine: &Shared,
    keyword: &str,
    log: &Log,
    report: Option<ReportFn>,
    outage: &Outage,
    timeout_ms: u64,
) -> CrawlResult<usize> {
    let base = engine
        .config
        .raw("SOLIDTORRENTS_API_BASE")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "https://bitsearch.eu".into());
    let timeout = timeout_ms.clamp(1_000, WEBSITE_TIMEOUT_MS);
    let mut successes = Vec::new();
    let mut errors = Vec::new();
    let mut more = false;
    let mut skipped = false;

    throw_if_cancelled()?;
    let pages = ["seeders", "size"].map(|sort| {
        let base = &base;
        async move {
            let mut url = url::Url::parse(base)
                .and_then(|b| b.join("/search"))
                .map_err(|_| CrawlError::new("Invalid BitSearch website URL"))?;
            url.query_pairs_mut()
                .append_pair("q", keyword)
                .append_pair("sort", sort);
            let client = engine
                .net
                .bitsearch_client(&url, false)
                .await
                .map_err(CrawlError::new)?;

            let logged_url = url.clone();
            let page = outage
                .limit(http::logged(
                    engine,
                    SOURCE,
                    &logged_url,
                    "GET",
                    false,
                    http::send_with(
                        &client,
                        Req::get(url.as_str()).text().timeout(timeout),
                        url,
                        None,
                    ),
                ))
                .await;
            let response = page.inspect_err(|err| outage.note_error(err))?;
            super::super::runtime::blocking(move || parse(&response.text())).await
        }
    });
    for result in futures::future::join_all(pages).await {
        throw_if_cancelled()?;
        match result {
            Ok((items, has_more, malformed)) => {
                skipped |= malformed;
                successes.push(items);
                more |= has_more;
            }
            Err(err) => errors.push(err),
        }
    }
    if successes.is_empty() {
        let telling = errors
            .iter()
            .position(crate::engine::search::scheduler::is_rate_limit_error)
            .or_else(|| errors.iter().position(|err| server_error(err).is_some()));
        return Err(errors.remove(telling.unwrap_or(0)));
    }
    if let Some(report) = report {
        report(
            json!({"pagesFetched": successes.len(), "pagesRequested": 2, "partial": skipped || more || !errors.is_empty(), "siteLimit": more,
            "reason": if skipped { "BitSearch skipped unrecognized release rows." } else if more || !errors.is_empty() { "API unavailable; public website fallback has limited coverage." } else { "API unavailable; public website fallback." }, "fallback": "website"}),
        );
    }
    let limited = errors
        .into_iter()
        .find(crate::engine::search::scheduler::is_rate_limit_error);
    let saved = save_matches(
        engine,
        successes,
        log,
        "public website fallback, size/seeders",
    )
    .await?;
    if let Some(err) = limited {
        return Err(err);
    }
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_neighbors_do_not_discard_valid_website_cards() {
        let good = r#"<div class="torrent-result-card"><h3><a href="/torrent/1">Example</a></h3><a href="magnet:?xt=urn:btih:1111111111111111111111111111111111111111">Get</a><div class="torrent-result-meta"><span>2 GB</span></div></div>"#;
        let bad = r#"<div class="torrent-result-card">Unknown</div>"#;
        assert!(parse(bad).is_err());
        assert!(!parse(good).unwrap().2);
        let (items, more, partial) = parse(&format!("{good}{bad}")).unwrap();
        assert_eq!(items.len(), 1);
        assert!(!more && partial);
        assert!(parse("<div>No results found</div>").unwrap().0.is_empty());
    }
}
