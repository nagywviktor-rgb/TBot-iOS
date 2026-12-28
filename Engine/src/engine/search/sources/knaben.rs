use crate::engine::search::crawl_utils::guess_category;
use crate::engine::search::http::{self, Req, CRAWLER_UA};
use crate::engine::search::library::write::save_torrents;
use crate::engine::search::sources::runtime::row_of;
use crate::engine::search::task::{CrawlError, CrawlResult};
use crate::engine::search::util::{
    encode_uri_component, format_bytes, int_or_zero, iso, iso_now, js_string, number_or_zero,
    parse_date, truthy, truthy_opt, Row,
};
use crate::engine::search::{Log, ReportFn};
use crate::engine::shared;
use crate::engine::Shared;
use serde_json::{json, Value};

const SOURCE: &str = "Knaben";
const KNABEN_API: &str = "https://api.knaben.org/v1";

const MOVIES: u32 = 3000000;
const TV: u32 = 2000000;

pub(crate) async fn source_meta(source: &str, seeders: Value, leechers: Value) -> Option<Value> {
    match shared::call_blocking(
        "result-activity.sourceMeta",
        json!([source, seeders, leechers]),
    ) {
        Ok(value @ Value::String(_)) => Some(value),
        _ => None,
    }
}

pub(crate) fn js_date_iso(value: &Value) -> CrawlResult<String> {
    let ms = match value {
        Value::Number(n) => n
            .as_f64()
            .filter(|f| f.is_finite())
            .map(|f| f.trunc() as i64),
        Value::Bool(b) => Some(*b as i64),
        Value::Null => Some(0),
        other => parse_date(&js_string(Some(other))),
    };

    ms.filter(|ms| ms.unsigned_abs() <= 8_640_000_000_000_000)
        .map(iso)
        .ok_or_else(|| CrawlError::new("Invalid time value"))
}

fn endpoint(engine: &Shared) -> String {
    #[cfg(any())]
    if let Some(url) = engine.config.raw("TBOT_TEST_KNABEN_URL") {
        return url;
    }
    let _ = engine;
    KNABEN_API.to_string()
}

async fn rows_from_hits(hits: &[Value]) -> CrawlResult<Vec<Row>> {
    let mut rows = Vec::new();
    for h in hits {
        if !(truthy_opt(h.get("hash")) && truthy_opt(h.get("title")) && truthy_opt(h.get("bytes")))
        {
            continue;
        }
        let title = js_string(h.get("title"));
        let info_hash = js_string(h.get("hash")).to_lowercase();
        if !crate::re!(r"^[0-9a-f]{40}$").is_match(&info_hash) {
            continue;
        }

        let listed = js_string(h.get("magnetUrl"));
        let listed_matches = listed.to_ascii_lowercase().starts_with("magnet:")
            && crate::re!(r"(?i)xt=urn:btih:([0-9a-f]{40})")
                .captures(&listed)
                .is_some_and(|c| c[1].eq_ignore_ascii_case(&info_hash));
        let magnet = if listed_matches {
            listed
        } else {
            format!(
                "magnet:?xt=urn:btih:{info_hash}&dn={}&tr=udp://tracker.opentrackr.org:1337/announce&tr=udp://tracker.openbittorrent.com:80/announce&tr=udp://tracker.coppersurfer.tk:6969/announce",
                encode_uri_component(&title)
            )
        };
        let bytes = h.get("bytes").cloned().unwrap_or(Value::from(0));
        let seeders = h.get("seeders").cloned().unwrap_or(Value::Null);
        let peers = h.get("peers").cloned().unwrap_or(Value::Null);
        let published = match h.get("date") {
            Some(date) if truthy(date) => js_date_iso(date)?,
            _ => iso_now(),
        };
        let mut row = row_of(json!({
            "title": title,
            "info_hash": info_hash,
            "magnet_link": magnet,
            "size_bytes": bytes,
            "size_text": format_bytes(number_or_zero(Some(&bytes))),
            "seeders": int_or_zero(Some(&seeders)),
            "leechers": int_or_zero(Some(&peers)),
            "category": guess_category(&title),
            "source": SOURCE,
            "published_date": published,
        }));
        if let Some(meta) = source_meta(SOURCE, seeders, peers).await {
            row.insert("resource_meta".into(), meta);
        }
        rows.push(row);
    }
    Ok(rows)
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
    let req = Req::post_json(endpoint(engine), body)
        .header("Content-Type", "application/json")
        .header("User-Agent", CRAWLER_UA)
        .timeout(8000);

    http::hedged(
        std::time::Duration::from_secs(4),
        std::time::Duration::from_secs(8),
        |left, backup| {
            let req = req.clone().timeout(left.as_millis() as u64);
            async move {
                let response = http::send_copy(engine, Some(SOURCE), req, None, backup).await?;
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

pub async fn search(engine: &Shared, keyword: &str, log: &Log) -> CrawlResult<usize> {
    search_with_report(engine, keyword, log, None).await
}

pub async fn search_with_report(
    engine: &Shared,
    keyword: &str,
    log: &Log,
    report: Option<ReportFn>,
) -> CrawlResult<usize> {
    log(&format!("Querying Knaben API for \"{keyword}\"..."));
    let result = async {
        let (movies, tv) = tokio::join!(category_hits(engine, keyword, MOVIES), category_hits(engine, keyword, TV));
        if let Some(report) = &report {
            let answered = usize::from(movies.is_ok()) + usize::from(tv.is_ok());
            report(json!({"pagesRequested":2,"pagesFetched":answered,"partial":answered<2,
                "reason":if answered<2 { "A Knaben category failed; movie/TV coverage is incomplete." } else { "" }}));
        }

        let (movies, tv) = match (movies, tv) {
            (Ok(movies), Ok(tv)) => (movies, tv),
            (Ok(movies), Err(err)) => {
                log(&format!("Knaben TV request failed: {}", err.message));
                (movies, Vec::new())
            }
            (Err(err), Ok(tv)) => {
                log(&format!("Knaben movie request failed: {}", err.message));
                (Vec::new(), tv)
            }
            (Err(movie_err), Err(tv_err)) => {
                if crate::engine::search::scheduler::is_rate_limit_error(&tv_err) && !crate::engine::search::scheduler::is_rate_limit_error(&movie_err) {
                    return Err(tv_err);
                }
                return Err(movie_err);
            }
        };

        let film_hashes: std::collections::HashSet<String> = movies.iter().map(|h| js_string(h.get("hash")).to_lowercase()).collect();
        let hits: Vec<Value> = movies.into_iter().chain(tv.into_iter().filter(|h| !film_hashes.contains(&js_string(h.get("hash")).to_lowercase()))).collect();
        let rows = rows_from_hits(&hits).await?;
        log(&format!("Knaben search: Found {} results. Saving...", rows.len()));
        save_torrents(engine, rows).await.map_err(CrawlError::new)
    }
    .await;
    if let Err(err) = &result {
        log(&format!("Knaben on-demand search failed: {}", err.message));
    }
    result
}
