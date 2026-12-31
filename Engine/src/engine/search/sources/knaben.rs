use crate::engine::search::crawl_utils::guess_category;
use crate::engine::search::http::{self, Req, CRAWLER_UA};
use crate::engine::search::library::write::save_torrents;
use crate::engine::search::sources::runtime::row_of;
use crate::engine::search::task::{CrawlError, CrawlResult};
use crate::engine::search::util::{
    encode_uri_component, format_bytes, int_or_zero, iso, js_string, number_or_zero, parse_date,
    Row,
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

pub(crate) fn publication_date(value: Option<&Value>) -> Option<String> {
    let ms = match value? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => parse_date(s),
        _ => None,
    }?;
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .filter(|d| d.timestamp() > 0)
        .map(|_| iso(ms))
}

fn endpoint(engine: &Shared) -> String {
    let _ = engine;
    KNABEN_API.to_string()
}

async fn rows_from_hits(hits: &[Value]) -> CrawlResult<Vec<Row>> {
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

pub async fn search_with_report(
    engine: &Shared,
    keyword: &str,
    log: &Log,
    report: Option<ReportFn>,
) -> CrawlResult<usize> {
    log(&format!("Querying Knaben API for \"{keyword}\"..."));
    let result = async {
        let (movies, tv) = tokio::join!(category_hits(engine, keyword, MOVIES), category_hits(engine, keyword, TV));
        let answered=usize::from(movies.is_ok())+usize::from(tv.is_ok());
        let limited=[movies.as_ref().err(),tv.as_ref().err()].into_iter().flatten().find(|err|crate::engine::search::scheduler::is_rate_limit_error(err)).cloned();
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

        let mut rows=rows_from_hits(&movies).await?;
        let mut shows=rows_from_hits(&tv).await?;
        let rejected=movies.len()+tv.len()-rows.len()-shows.len();
        rows.append(&mut shows);
        rows=crate::engine::search::crawl_utils::dedupe_torrent_rows(rows);
        if let Some(report)=&report {
            report(json!({"pagesRequested":2,"pagesFetched":answered,"rejected":rejected,"partial":answered<2||rejected>0,
                "reason":if answered<2 {"A Knaben category failed."}else if rejected>0 {"Some Knaben rows were malformed."}else{""}}));
        }
        if rows.is_empty() && rejected>0{return Err(limited.unwrap_or_else(||CrawlError::new("Invalid Knaben results.")));}
        log(&format!("Knaben search: Found {} results. Saving...", rows.len()));
        let saved=save_torrents(engine, rows).await.map_err(CrawlError::new)?;
        if let Some(err)=limited {return Err(err);}
        Ok(saved)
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
    #[tokio::test]
    async fn bad_optional_date_is_unknown() {
        let hits = vec![
            json!({"title":"Example","hash":"a".repeat(40),"bytes":500,"date":"not a date"}),
            json!({"title":"Other","bytes":2,"hash":"invalid"}),
        ];
        let rows = rows_from_hits(&hits).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0]["published_date"].is_null());
    }
}
