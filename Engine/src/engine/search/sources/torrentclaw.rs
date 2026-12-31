use super::knaben::{publication_date, source_meta};
use super::runtime::row_of;
use crate::engine::search::crawl_utils::{
    dedupe_torrent_rows, extract_plausible_magnet_hash, guess_category, magnet_btih,
};
use crate::engine::search::http::{self, axios_config_headers, Req};
use crate::engine::search::library::write::save_torrents;
use crate::engine::search::task::{CrawlError, CrawlResult};
use crate::engine::search::util::{format_bytes, int_or_zero, number_or_zero, Row};
use crate::engine::search::{Log, ReportFn};
use crate::engine::Shared;
use serde_json::{json, Value};

const SOURCE: &str = "Torrent Claw (VIP)";

pub async fn search(
    engine: &Shared,
    keyword: &str,
    log: &Log,
    report: Option<ReportFn>,
) -> CrawlResult<usize> {
    let api_key = crate::engine::credentials::value(engine, "torrentclaw", "apiKey");
    if api_key.is_empty() {
        log("Torrent Claw (VIP): skipped — TORRENTCLAW_API_KEY is not configured.");
        return Err(CrawlError::new(
            "Torrent Claw is not configured. Add the API key in Settings.",
        ));
    }
    log(&format!("Querying Torrent Claw (VIP) for \"{keyword}\"..."));
    let base = engine
        .config
        .raw("TORRENTCLAW_API_BASE")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "https://torrentclaw.com".into());
    let result: CrawlResult<usize> = async {
        let req = Req::get(format!("{base}/api/v1/search"))
            .query("q", keyword)
            .query("limit", "50")
            .query("sort", "seeders")
            .headers(axios_config_headers())
            .header("Authorization", format!("Bearer {api_key}"))
            .timeout(12_000);
        let response = http::send(engine, Some(SOURCE), req, None).await?;
        let data = response.data();
        let results = match data.get("results") {
            Some(Value::Array(list)) => Some(list.clone()),
            _ => None,
        };
        let Some(results) = results else {
            let raw = response.text();
            let blocked = http::waf::check_waf_response(SOURCE, &raw, &**log)
                || super::runtime::is_challenge(&raw);
            let mut err = if blocked {
                CrawlError::new(
                    "Torrent Claw (VIP) returned a WAF/challenge page instead of search JSON.",
                )
                .code("TBOT_SOURCE_BLOCKED")
            } else {
                let detail = data
                    .get("error")
                    .or_else(|| data.get("message"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let message = match detail {
                    Some(detail) => {
                        format!("Torrent Claw (VIP) returned an invalid search response: {detail}")
                    }
                    None => "Torrent Claw (VIP) returned an invalid search response.".into(),
                };
                CrawlError::new(message).code("TBOT_INVALID_SOURCE_BODY")
            };
            err.status = Some(response.status);
            err.has_response = true;
            err.retry_after = response.header("retry-after");
            err.data = Some(Box::new(data));
            return Err(err);
        };
        let (rows, rejected) = parse_results(&results).await;
        if let Some(report) = report {
            report(
                json!({"pagesFetched":1,"pagesRequested":1,"rejected":rejected,"partial":rejected>0,
            "reason":if rejected>0 {"Some Torrent Claw results were malformed."}else{""}}),
            );
        }
        if rows.is_empty() && rejected > 0 {
            return Err(
                CrawlError::new("Invalid Torrent Claw result structure.").code("TBOT_LAYOUT")
            );
        }
        if rows.is_empty() {
            log("Torrent Claw (VIP): no results.");
            return Ok(0);
        }
        log(&format!(
            "Torrent Claw (VIP): Found {} torrents. Saving...",
            rows.len()
        ));
        let saved = save_torrents(engine, dedupe_torrent_rows(rows))
            .await
            .map_err(CrawlError::new)?;
        log(&format!("Torrent Claw (VIP): saved {saved} entries"));
        Ok(saved)
    }
    .await;
    if let Err(err) = &result {
        log(&format!(
            "Torrent Claw (VIP) search failed: {}",
            err.message
        ));
    }
    result
}

async fn parse_results(results: &[Value]) -> (Vec<Row>, usize) {
    let mut rows = Vec::new();
    let mut rejected = 0;
    for r in results {
        let content = match r.get("contentType").and_then(Value::as_str) {
            Some("show") => Some("TV Shows"),
            Some("movie") => Some("Movies"),
            _ => None,
        };
        let Some(items) = r.get("torrents").and_then(Value::as_array) else {
            rejected += 1;
            continue;
        };
        for t in items {
            let magnet = t
                .get("magnetUrl")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let Some(hash) = magnet_btih(magnet) else {
                rejected += 1;
                continue;
            };
            if let Some(declared) = t.get("infoHash").filter(|v| !v.is_null()) {
                if declared
                    .as_str()
                    .and_then(extract_plausible_magnet_hash)
                    .as_ref()
                    != Some(&hash)
                {
                    rejected += 1;
                    continue;
                }
            }
            let Some(title) = t
                .get("rawTitle")
                .and_then(Value::as_str)
                .filter(|t| !t.trim().is_empty())
                .or_else(|| r.get("title").and_then(Value::as_str))
                .map(str::trim)
                .filter(|t| !t.is_empty())
            else {
                rejected += 1;
                continue;
            };
            let size = number_or_zero(t.get("sizeBytes"));
            let seeders = t.get("seeders").cloned().unwrap_or(Value::Null);
            let leechers = t.get("leechers").cloned().unwrap_or(Value::Null);
            let published = publication_date(t.get("uploadedAt"));
            let mut row = row_of(json!({
                "title": title,
                "info_hash": hash,
                "magnet_link": magnet,
                "size_bytes": crate::engine::search::util::json_num(size),
                "size_text": format_bytes(size),
                "seeders": int_or_zero(Some(&seeders)),
                "leechers": int_or_zero(Some(&leechers)),
                "category": content.unwrap_or_else(|| guess_category(title)),
                "source": SOURCE,
                "published_date": published,
            }));
            if let Some(meta) = source_meta(SOURCE, seeders, leechers).await {
                row.insert("resource_meta".into(), meta);
            }
            rows.push(row);
        }
    }

    (rows, rejected)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn nested_identity_and_unknown_date() {
        let h = "a".repeat(40);
        let magnet = format!("magnet:?xt=urn:btih:{h}");
        let (rows,rejected)=parse_results(&[json!({"torrents":{}}),json!({"title":"Example","torrents":[{"magnetUrl":magnet,"infoHash":h,"uploadedAt":"broken"},{"magnetUrl":magnet,"infoHash":"b".repeat(40)}]})]).await;
        assert_eq!((rows.len(), rejected), (1, 2));
        assert!(rows[0]["published_date"].is_null());
        assert_eq!(parse_results(&[json!({"torrents":[]})]).await.1, 0);
    }
}
