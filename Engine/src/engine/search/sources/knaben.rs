use super::runtime::{attach_activity, publication_date, row_of};
use crate::engine::search::crawl_utils::{dedupe_torrent_rows, guess_category};
use crate::engine::search::http::{self, Req, CRAWLER_UA};
use crate::engine::search::library::write::save_torrents;
use crate::engine::search::scheduler::is_rate_limit_error;
use crate::engine::search::task::{CrawlError, CrawlResult};
use crate::engine::search::util::{
    encode_uri_component, format_bytes, int_or_zero, js_string, number_or_zero, Row,
};
use crate::engine::search::{Log, ReportFn};
use crate::engine::Shared;
use serde_json::{json, Value};

const SOURCE: &str = "Knaben";
const KNABEN_API: &str = "https://api.knaben.org/v1";

const MOVIES: u32 = 3000000;
const TV: u32 = 2000000;

fn rows_from_hits(hits: &[Value]) -> Vec<Row> {
    let mut rows = Vec::new();
    for h in hits {
        let Some(title) = h
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if number_or_zero(h.get("bytes")) <= 0.0 {
            continue;
        }
        let info_hash = js_string(h.get("hash")).to_lowercase();
        if !crate::re!(r"^[0-9a-f]{40}$").is_match(&info_hash) {
            continue;
        }

        let listed = js_string(h.get("magnetUrl"));
        let listed_matches =
            crate::engine::search::crawl_utils::magnet_btih(&listed).as_ref() == Some(&info_hash);
        let magnet = if listed_matches {
            listed
        } else {
            format!(
                "magnet:?xt=urn:btih:{info_hash}&dn={}&tr=udp://tracker.opentrackr.org:1337/announce&tr=udp://tracker.openbittorrent.com:80/announce&tr=udp://tracker.coppersurfer.tk:6969/announce",
                encode_uri_component(title)
            )
        };
        let bytes = h.get("bytes").cloned().unwrap_or(Value::from(0));
        let seeders = h.get("seeders").cloned().unwrap_or(Value::Null);
        let peers = h.get("peers").cloned().unwrap_or(Value::Null);
        let published = publication_date(h.get("date"));
        let mut row = row_of(json!({
            "title": title,
            "info_hash": info_hash,
            "magnet_link": magnet,
            "size_bytes": bytes,
            "size_text": format_bytes(number_or_zero(Some(&bytes))),
            "seeders": int_or_zero(Some(&seeders)),
            "leechers": int_or_zero(Some(&peers)),
            "category": guess_category(title),
            "source": SOURCE,
            "published_date": published,
        }));
        attach_activity(&mut row, SOURCE, seeders, peers);
        rows.push(row);
    }
    rows
}

async fn category_hits(engine: &Shared, keyword: &str, category: u32) -> CrawlResult<Vec<Value>> {
    let body = json!({
        "search_type": "80%",
        "search_field": "title",
        "query": keyword,
        "order_by": "seeders",
        "order_direction": "desc",
        "categories": [category],
        "from": 0,
        "size": 100,
        "hide_unsafe": true,
        "hide_xxx": true
    });
    let req = Req::post_json(KNABEN_API, body)
        .header("Content-Type", "application/json")
        .header("User-Agent", CRAWLER_UA)
        .timeout(8000);

    http::hedged(
        std::time::Duration::from_secs(4),
        std::time::Duration::from_secs(8),
        |left, backup| {
            let req = req.clone().timeout(left.as_millis() as u64);
            async move {
                let response = http::send(engine, SOURCE, req, backup).await?;
                super::runtime::blocking(move || {
                    let mut data = response.data();
                    if let Some(Value::Array(hits)) = data.get_mut("hits") {
                        return Ok(std::mem::take(hits));
                    }
                    let mut error = CrawlError::new("Knaben returned an invalid search response.")
                        .code("TBOT_INVALID_SOURCE_BODY");
                    error.status = Some(response.status);
                    error.has_response = true;
                    error.retry_after = response.header("retry-after");
                    error.data = Some(Box::new(data));
                    Err(error)
                })
                .await
            }
        },
    )
    .await
}

pub async fn search_with_report(
    engine: &Shared,
    keyword: &str,
    log: &Log,
    report: Option<ReportFn>,
) -> CrawlResult<usize> {
    log(&format!("Querying Knaben API for \"{keyword}\"..."));
    let result = async {
        let (movies, tv) = tokio::join!(
            category_hits(engine, keyword, MOVIES),
            category_hits(engine, keyword, TV)
        );
        let (hits, failure) = match (movies, tv) {
            (Ok(mut movies), Ok(tv)) => {
                movies.extend(tv);
                (movies, None)
            }
            (Ok(hits), Err(err)) => {
                log(&format!("Knaben TV request failed: {}", err.message));
                (hits, Some(err))
            }
            (Err(err), Ok(hits)) => {
                log(&format!("Knaben movie request failed: {}", err.message));
                (hits, Some(err))
            }
            (Err(movie), Err(show)) => {
                return Err(
                    if is_rate_limit_error(&show) && !is_rate_limit_error(&movie) {
                        show
                    } else {
                        movie
                    },
                );
            }
        };
        let rows = rows_from_hits(&hits);
        let rejected = hits.len() - rows.len();
        let rows = dedupe_torrent_rows(rows);
        if let Some(report) = &report {
            let reason = if failure.is_some() {
                "A Knaben category failed."
            } else if rejected > 0 {
                "Some Knaben rows were malformed."
            } else {
                ""
            };
            report(json!({
                "pagesRequested": 2, "pagesFetched": if failure.is_some() { 1 } else { 2 },
                "rejected": rejected, "partial": !reason.is_empty(), "reason": reason
            }));
        }
        let limited = failure.filter(is_rate_limit_error);
        if rows.is_empty() && rejected > 0 {
            return Err(limited.unwrap_or_else(|| CrawlError::new("Invalid Knaben results.")));
        }
        log(&format!(
            "Knaben search: Found {} results. Saving...",
            rows.len()
        ));
        let saved = save_torrents(engine, rows).await.map_err(CrawlError::new)?;
        limited.map_or(Ok(saved), Err)
    }
    .await;
    if let Err(err) = &result {
        log(&format!("Knaben on-demand search failed: {}", err.message));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bad_optional_date_is_unknown() {
        let hits = vec![
            json!({"title":"Example","hash":"a".repeat(40),"bytes":500,"date":"not a date"}),
            json!({"title":"Other","bytes":2,"hash":"invalid"}),
        ];
        let rows = rows_from_hits(&hits);
        assert_eq!(rows.len(), 1);
        assert!(rows[0]["published_date"].is_null());
    }
}
