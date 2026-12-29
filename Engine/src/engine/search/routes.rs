use super::library::links::{get_alt_magnets, promote_pending_torrent};
use super::library::search::{
    canonicalize_category, canonicalize_timeframe, parse_query_operators, ParsedQuery, SearchParams,
};
use super::library::translate;
use super::live;
use super::sources;
use super::task::CrawlError;
use super::titles::clean_title_for_poster_lookup;
use super::tmdb::{resolve_title_identity, sanitize_user_text, search_pick};
use super::util::{encode_uri_component, has_cjk, parse_int, sha1_hex, truthy, Row};
use crate::engine::{json_error, shared, Shared};
use crate::log::log;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::future::{BoxFuture, FutureExt, Shared as SharedFuture};
use http::StatusCode;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/torrents", get(torrents))
        .route("/api/torrents/{id}/resolve-magnet", post(resolve_magnet))
        .route("/api/torrents/{id}/alt-magnets", get(alt_magnets))
        .route("/api/torrents/{id}/resolve-alt", post(resolve_alt))
        .route("/api/alist/resolve", post(alist_resolve))
}

type Params = HashMap<String, String>;

fn param<'a>(params: &'a Params, key: &str) -> &'a str {
    params.get(key).map(String::as_str).unwrap_or("")
}

pub fn clamp_limit(raw: &str) -> i64 {
    let parsed = parse_int(raw).filter(|n| *n != 0).unwrap_or(50);
    parsed.clamp(1, 1000)
}

pub fn clamp_offset(raw: &str) -> i64 {
    parse_int(raw).unwrap_or(0).clamp(0, 5_000_000)
}

pub const DIRECTION_ZH_EN: &str = "zh\u{e2}\u{2020}\u{2019}en";
pub const DIRECTION_EN_ZH: &str = "en\u{e2}\u{2020}\u{2019}zh";

const DEDUP_PAGE_DEPTH: i64 = 5000;
const DEDUP_TOTAL_PROBE_ROWS: i64 = 2000;
const DEDUP_MAX_RAW_SCAN: i64 = 40000;
const DEDUP_MIN_CHUNK: i64 = 2500;

pub struct Page {
    pub items: Vec<Value>,
    pub total: i64,
    pub total_is_estimate: bool,
    pub has_more: bool,
    pub scan_limited: bool,
}

fn rows_of(answer: Value) -> Vec<Value> {
    match answer {
        Value::Array(rows) => rows,
        _ => Vec::new(),
    }
}

async fn relevant(rows: Vec<Value>, filter: &Option<Value>) -> Result<Vec<Value>, String> {
    match filter {
        Some(options) => Ok(rows_of(
            shared::call(
                "stack-filter.relevantItems",
                Value::Array(vec![Value::Array(rows), options.clone()]),
            )
            .await?,
        )),
        None => Ok(rows),
    }
}

async fn merge_rows(rows: Vec<Value>) -> Result<Vec<Value>, String> {
    Ok(rows_of(
        shared::call(
            "release-identity.mergeRows",
            Value::Array(vec![Value::Array(rows)]),
        )
        .await?,
    ))
}

fn constrained_rows(rows: Vec<Value>, parsed: &ParsedQuery, explicit_source: &str) -> Vec<Value> {
    let allowed = parsed.sources(explicit_source);
    if allowed.is_empty() && parsed.extracted_qualities.is_empty() {
        return rows;
    }
    let matches = |item: &Value| {
        parsed.matches_row(
            item["title"].as_str().unwrap_or(""),
            item["source"].as_str().unwrap_or(""),
            &allowed,
        )
    };
    let mut result = Vec::with_capacity(rows.len());
    for row in rows {
        if row["_altMagnets"]
            .as_array()
            .is_some_and(|alts| !alts.is_empty())
        {
            result.extend(
                crate::engine::native_shared::resources::identity::expanded_releases(row)
                    .filter(matches),
            );
        } else if matches(&row) {
            result.push(row);
        }
    }
    result
}

pub(crate) async fn fetch_deduped_page_from(
    engine: &Shared,
    db: &std::sync::Arc<crate::engine::db::Db>,
    params: &SearchParams,
) -> Result<Page, String> {
    let target = DEDUP_PAGE_DEPTH.min(params.offset + params.limit);
    if params.offset >= DEDUP_PAGE_DEPTH {
        return Ok(Page {
            items: vec![],
            total: DEDUP_PAGE_DEPTH,
            total_is_estimate: true,
            has_more: false,
            scan_limited: true,
        });
    }
    let mut accepted: Vec<Value> = Vec::new();
    let mut merged: Vec<Value> = Vec::new();
    let mut raw_offset = 0i64;
    let mut exhausted = false;
    let parsed = params
        .parsed
        .as_ref()
        .map(std::borrow::Cow::Borrowed)
        .unwrap_or_else(|| {
            std::borrow::Cow::Owned(parse_query_operators(&params.query, &params.source))
        });

    let mut scan = super::library::search::OrderedScan::open(
        engine,
        db,
        &SearchParams {
            offset: 0,
            ..params.clone()
        },
        DEDUP_MAX_RAW_SCAN,
    )
    .await?;
    while !exhausted && raw_offset < DEDUP_MAX_RAW_SCAN {
        if merged.len() as i64 > target && raw_offset >= DEDUP_TOTAL_PROBE_ROWS {
            break;
        }
        let page_deficit = (target + 1 - merged.len() as i64).max(0);
        let probe_deficit = (DEDUP_TOTAL_PROBE_ROWS - raw_offset).max(0);
        let want = page_deficit
            .max(probe_deficit)
            .max(DEDUP_MIN_CHUNK)
            .min(DEDUP_MAX_RAW_SCAN - raw_offset);
        let stage = std::time::Instant::now();
        let rows = scan.next_chunk(want).await?;
        crate::engine::search::request_log::profile(|| {
            format!(
                "library scan ms={} rows={}",
                stage.elapsed().as_millis(),
                rows.len()
            )
        });
        if rows.is_empty() {
            exhausted = true;
            break;
        }
        raw_offset += rows.len() as i64;
        if (rows.len() as i64) < want {
            exhausted = true;
        }
        let releases = constrained_rows(
            rows.into_iter().map(Value::Object).collect(),
            &parsed,
            &params.source,
        );
        accepted.extend(relevant(releases, &params.filter_options).await?);
        crate::engine::search::request_log::profile(|| {
            format!(
                "library filter ms={} rows={}",
                stage.elapsed().as_millis(),
                accepted.len()
            )
        });

        let rows = if exhausted || raw_offset >= DEDUP_MAX_RAW_SCAN {
            std::mem::take(&mut accepted)
        } else {
            accepted.clone()
        };
        merged = merge_rows(rows).await?;
        crate::engine::search::request_log::profile(|| {
            format!(
                "library merge ms={} rows={}",
                stage.elapsed().as_millis(),
                merged.len()
            )
        });
    }
    drop(scan);
    let total = merged.len() as i64;
    let start = (params.offset as usize).min(merged.len());
    let end = (target as usize).min(merged.len()).max(start);
    merged.truncate(end);
    Ok(Page {
        items: merged.drain(start..).collect(),
        total,
        total_is_estimate: !exhausted,
        scan_limited: (!exhausted && raw_offset >= DEDUP_MAX_RAW_SCAN)
            || (target >= DEDUP_PAGE_DEPTH && total > target),
        has_more: total > target && target < DEDUP_PAGE_DEPTH,
    })
}

fn no_cache(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        http::header::CACHE_CONTROL,
        http::HeaderValue::from_static("no-store, no-cache, must-revalidate, proxy-revalidate"),
    );
    headers.insert(
        http::header::PRAGMA,
        http::HeaderValue::from_static("no-cache"),
    );
    headers.insert(http::header::EXPIRES, http::HeaderValue::from_static("0"));
    response
}

async fn torrents(State(engine): State<Shared>, Query(params): Query<Params>) -> Response {
    let started = std::time::Instant::now();
    let result = torrents_inner(&engine, &params).await;
    let took = started.elapsed().as_millis();
    if took >= 500 {
        log(format!("[API Torrents] Slow page: {took} ms"));
    }
    match result {
        Ok(value) => no_cache(Json(value).into_response()),
        Err(message) => {
            log(format!("[API Torrents] Error: {message}"));
            no_cache(json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Search failed. See the server log for details.",
            ))
        }
    }
}

async fn translation_info(engine: &Shared, query: &str) -> Value {
    if has_cjk(query) {
        if let Some(en) = translate::english_translation(engine, query).await {
            if en.to_lowercase() != query.to_lowercase() {
                return json!({ "original": query, "translated": en, "direction": DIRECTION_ZH_EN, "source": translate::translation_source(query).unwrap_or_else(|| "local".into()) });
            }
        }
    } else if let Some(zh) = translate::chinese_translation(engine, query).await {
        if zh.to_lowercase() != query.to_lowercase() {
            return json!({ "original": query, "translated": zh, "direction": DIRECTION_EN_ZH, "source": translate::translation_source(query).unwrap_or_else(|| "local".into()) });
        }
    }
    Value::Null
}

async fn torrents_inner(engine: &Shared, params: &Params) -> Result<Value, String> {
    torrents_from(engine, &engine.db, params).await
}

pub(crate) async fn torrents_from(
    engine: &Shared,
    db: &std::sync::Arc<crate::engine::db::Db>,
    params: &Params,
) -> Result<Value, String> {
    let query = sanitize_user_text(param(params, "query"));
    let category = {
        let c = canonicalize_category(&sanitize_user_text(param(params, "category")));
        if c.is_empty() {
            "All".to_string()
        } else {
            c
        }
    };
    let or = |value: String, fallback: &str| {
        if value.is_empty() {
            fallback.to_string()
        } else {
            value
        }
    };
    let source = or(sanitize_user_text(param(params, "source")), "All");
    let sort_by = or(sanitize_user_text(param(params, "sortBy")), "seeders");
    let order = or(sanitize_user_text(param(params, "order")), "DESC");
    let limit = clamp_limit(param(params, "limit"));
    let offset = clamp_offset(param(params, "offset"));
    let timeframe = canonicalize_timeframe(&sanitize_user_text(param(params, "timeframe")));
    let live_search = params
        .get("searchId")
        .filter(|s| !s.is_empty())
        .and_then(|id| live::get(engine, id));

    let parsed = parse_query_operators(&query, &source);
    let title_query = parsed.title_with_year.clone();
    let selected_pick = search_pick(
        params.get("pick").map(String::as_str),
        &title_query,
        &category,
    )
    .await;
    let identity_future = async {
        if title_query.is_empty() {
            Value::Null
        } else {
            resolve_title_identity(engine, &title_query, &selected_pick).await
        }
    };
    let translation_future = async {
        let mut info = Value::Null;
        let mut degraded = false;
        if title_query.trim().chars().count() >= 2 {
            info = translation_info(engine, &title_query).await;

            if info.is_null() && !translate::translation_available(engine) {
                degraded = true;
            }
        }
        (info, degraded)
    };
    let stage = std::time::Instant::now();
    let (identity, (translation, degraded)) = tokio::join!(identity_future, translation_future);
    crate::engine::search::request_log::profile(|| {
        format!("final identity ms={}", stage.elapsed().as_millis())
    });
    let title_identity = if truthy(&identity) {
        identity
    } else {
        selected_pick.clone()
    };
    let filter_options = if parsed.clean_query.is_empty() && !truthy(&title_identity) {
        None
    } else {
        Some(
            json!({ "query": title_query, "translation": translation, "exactPickMeta": title_identity, "lessCertain": true }),
        )
    };
    let title_aliases: Vec<String> = title_identity
        .get("aliases")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let search = SearchParams {
        query: query.clone(),
        category: category.clone(),
        source,
        sort_by,
        order,
        limit,
        offset,
        timeframe,
        title_aliases,
        filter_options: filter_options.clone(),
        parsed: Some(parsed.clone()),
    };

    let all_cached = param(params, "allCached") == "1" && offset == 0;
    let mut page = fetch_deduped_page_from(
        engine,
        db,
        &SearchParams {
            limit: if all_cached { DEDUP_PAGE_DEPTH } else { limit },
            ..search.clone()
        },
    )
    .await?;
    crate::engine::search::request_log::profile(|| {
        format!(
            "final library ms={} rows={}",
            stage.elapsed().as_millis(),
            page.items.len()
        )
    });
    let cached_has_more = !all_cached && page.has_more;
    let mut prepared = false;

    if let Some(live) = &live_search {
        if !live.is_cancelled() && offset == 0 {
            let held = live.held_items(engine).await?;
            crate::engine::search::request_log::profile(|| {
                format!(
                    "final held ms={} rows={}",
                    stage.elapsed().as_millis(),
                    held.len()
                )
            });
            if !held.is_empty() {
                let mut all: Vec<Value> = std::mem::take(&mut page.items);
                for item in constrained_rows(held, &parsed, &search.source) {
                    let item_category = item.get("category").and_then(Value::as_str).unwrap_or("");
                    if category != "All" && !item_category.is_empty() && item_category != category {
                        continue;
                    }
                    all.push(item);
                }
                let merged = merge_rows(all).await?;
                crate::engine::search::request_log::profile(|| {
                    format!(
                        "final merge ms={} rows={}",
                        stage.elapsed().as_millis(),
                        merged.len()
                    )
                });
                let items = relevant(merged, &filter_options).await?;
                crate::engine::search::request_log::profile(|| {
                    format!(
                        "final relevant ms={} rows={}",
                        stage.elapsed().as_millis(),
                        items.len()
                    )
                });
                prepared = true;
                page = Page {
                    total: items.len() as i64,
                    items,
                    total_is_estimate: page.total_is_estimate,
                    has_more: false,
                    scan_limited: page.scan_limited,
                };
            }
        }
    }

    let response_items = if prepared {
        page.items
    } else {
        relevant(page.items, &filter_options).await?
    };
    let items: Vec<Value> = response_items
        .into_iter()
        .map(|mut item| {
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if let Some(object) = item.as_object_mut() {
                object.insert(
                    "clean_title".into(),
                    json!(clean_title_for_poster_lookup(&title)),
                );
            }
            item
        })
        .collect();

    let enrich = param(params, "enrich") != "0";
    let mut hints = Value::Array(vec![]);
    let mut patterns = Value::Array(vec![]);
    if enrich && title_query.trim().chars().count() >= 2 {
        if !items.is_empty() {
            let rows: Vec<Row> = items
                .iter()
                .filter_map(|i| i.as_object().cloned())
                .collect();
            match super::library::mini4k::teacher_hints(engine, &rows).await {
                Ok(found) => hints = json!(found),
                Err(message) => log(format!(
                    "[API Torrents] Mini4k teacher lookup error: {message}"
                )),
            }
        }
        match super::library::mini4k::smart_stack_patterns(
            engine,
            &title_query,
            if translation.is_null() {
                None
            } else {
                Some(&translation)
            },
        )
        .await
        {
            Ok(found) => patterns = json!(found),
            Err(message) => log(format!(
                "[API Torrents] Mini4k pattern lookup error: {message}"
            )),
        }
    }
    let mut answer = json!({
        "items": items,
        "total": (items.len() as i64).max(page.total),
        "totalIsEstimate": page.total_is_estimate,
        "hasMore": page.has_more,
        "cachedHasMore": cached_has_more,
        "scanLimited": page.scan_limited,
        "searchComplete": live_search.as_ref().is_some_and(|l| l.is_finished()),
        "metadataList": [],
        "translationInfo": translation,
        "titleIdentity": title_identity,
        "translationDegraded": degraded,
        "translationDegradedDirection": if degraded { json!(if has_cjk(&query) { "zh→en" } else { "en→zh" }) } else { Value::Null },
        "mini4kTeacherHints": hints,
        "mini4kStackPatterns": patterns,
    });

    if param(params, "held") == "1" && offset == 0 && !cached_has_more {
        answer["heldRows"] = json!(crate::engine::results::held::keep(items));
    }
    Ok(answer)
}

#[derive(Clone, Debug)]
struct RouteError {
    status: u16,
    message: String,
}

impl From<CrawlError> for RouteError {
    fn from(err: CrawlError) -> Self {
        RouteError {
            status: 500,
            message: err.message,
        }
    }
}

impl From<String> for RouteError {
    fn from(message: String) -> Self {
        log(format!("[Resolve] Library error: {message}"));
        RouteError {
            status: 500,
            message: "Resolving the link failed. See the log for details.".into(),
        }
    }
}

fn route_error(err: &RouteError) -> Response {
    json_error(
        StatusCode::from_u16(err.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        &err.message,
    )
}

const RESOLVABLE_PENDING_SCHEMES: [&str; 5] =
    ["alist", "seedhub", "mini4k", "watchsomuch", "torrentela"];

fn lower_pending_scheme(link: &str) -> String {
    let Some(head) = link
        .get(..8)
        .filter(|head| head.eq_ignore_ascii_case("pending:"))
    else {
        return link.to_string();
    };
    let rest = &link[head.len()..];
    let scheme_end = rest.find(':').unwrap_or(rest.len());
    format!(
        "pending:{}{}",
        rest[..scheme_end].to_ascii_lowercase(),
        &rest[scheme_end..]
    )
}

fn describe_pending_link(value: &str) -> (bool, Option<String>, Option<String>) {
    let raw = value.trim();
    if !raw.to_lowercase().starts_with("pending:") {
        return (false, None, None);
    }
    let scheme = raw.split(':').nth(1).unwrap_or("").to_lowercase();
    if RESOLVABLE_PENDING_SCHEMES.contains(&scheme.as_str()) {
        return (true, Some(scheme), None);
    }
    let message = match scheme.as_str() {
        "qqsheet" => "QQSheet returned a masked VIP/login-only link for this row. Rerun QQSheet with a signed-in local Chrome debug session to replace it with the real link.",
        "cleanup" => "This release has no usable download link yet. The stored link was invalid and was parked during maintenance; it will be restored the next time a source re-crawls this release.",
        _ => "This release has no usable download link yet. It is waiting to be resolved by its source.",
    };
    (
        true,
        if scheme.is_empty() {
            None
        } else {
            Some(scheme)
        },
        Some(message.to_string()),
    )
}

fn hash_from_magnet(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"magnet:"))
    {
        let raw = crate::re!(r"(?i)btih:([a-z0-9]{32,40})(?:[^a-z0-9]|$)").captures(trimmed)?[1]
            .to_string();
        if raw.len() == 40 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(raw);
        }

        if raw.len() == 32 && crate::re!(r"(?i)^[a-z2-7]{32}$").is_match(&raw) {
            return super::crawl_utils::base32_to_hex(&raw);
        }
        return raw.chars().all(|c| c.is_ascii_hexdigit()).then_some(raw);
    }
    if trimmed
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"ed2k:"))
    {
        return Some(sha1_hex(trimmed));
    }
    None
}

struct Resolution {
    magnet: String,
    hash: String,
    size: f64,
}

fn seedhub_target(link: &str) -> Result<String, RouteError> {
    let raw = link.split(':').skip(3).collect::<Vec<_>>().join(":");
    let decoded = super::util::decode_uri_component(&raw).ok_or_else(|| RouteError {
        status: 500,
        message: "URI malformed".into(),
    })?;
    let candidate = if decoded.starts_with('/') {
        if decoded.starts_with("//") {
            return Err(RouteError {
                status: 500,
                message: "Invalid SeedHub redirect URL".into(),
            });
        }
        format!("https://sidhub.cc{decoded}")
    } else {
        decoded
    };
    let mut parsed = url::Url::parse(&candidate).map_err(|_| RouteError {
        status: 500,
        message: "Invalid SeedHub redirect URL".into(),
    })?;
    // Saved rows can contain absolute links from before the domain move.
    if matches!(parsed.host_str(), Some("www.seedhub.cc" | "seedhub.cc")) {
        parsed.set_host(Some("sidhub.cc")).map_err(|_| RouteError {
            status: 500,
            message: "Invalid SeedHub redirect URL".into(),
        })?;
    }
    if parsed.scheme() != "https"
        || parsed.host_str() != Some("sidhub.cc")
        || parsed.port().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(RouteError {
            status: 500,
            message: "Invalid SeedHub redirect URL".into(),
        });
    }
    Ok(parsed.into())
}

fn mini4k_target(link: &str) -> Result<String, RouteError> {
    let raw = link.split(':').skip(2).collect::<Vec<_>>().join(":");
    let decoded = super::util::decode_uri_component(&raw).ok_or_else(|| RouteError {
        status: 500,
        message: "URI malformed".into(),
    })?;
    let candidate = if decoded.starts_with('/') {
        if decoded.starts_with("//") {
            return Err(RouteError {
                status: 500,
                message: "Invalid Mini4k torrent URL".into(),
            });
        }
        format!("https://mini4k.io{decoded}")
    } else {
        decoded
    };
    let parsed = url::Url::parse(&candidate).map_err(|_| RouteError {
        status: 500,
        message: "Invalid Mini4k torrent URL".into(),
    })?;
    if parsed.scheme() != "https"
        || parsed.host_str() != Some("mini4k.io")
        || parsed.port().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !parsed.path().starts_with("/torrents/")
    {
        return Err(RouteError {
            status: 500,
            message: "Invalid Mini4k torrent URL".into(),
        });
    }
    Ok(parsed.into())
}

fn is_cloud_share(link: &str) -> bool {
    crate::engine::native_shared::resources::kind::describe(&json!(link))["kind"] == "cloud"
}

async fn resolve_pending_link(
    engine: &Shared,
    pending: &str,
    alist_path: Option<&str>,
    title: &str,
    fallback_size: f64,
) -> Result<Resolution, RouteError> {
    let link = lower_pending_scheme(pending);
    let (magnet, hash, size): (String, Option<String>, f64) = if let Some(rest) =
        link.strip_prefix("pending:alist:")
    {
        let path = alist_path.filter(|p| !p.is_empty()).unwrap_or(rest);
        let result = sources::alist::resolve_magnet(engine, path, title, None).await?;
        (
            result.magnet_link,
            Some(result.info_hash),
            result.size_bytes as f64,
        )
    } else if link.starts_with("pending:watchsomuch:") {
        let (hash, magnet) = sources::watchsomuch::resolve_magnet(engine, &link, title).await?;
        (magnet, Some(hash), fallback_size)
    } else if link.starts_with("pending:torrentela:") {
        let (hash, magnet) = sources::torrentela::resolve_magnet(engine, &link, title).await?;
        (magnet, Some(hash), fallback_size)
    } else if link.starts_with("pending:seedhub:") {
        let target = seedhub_target(&link)?;
        let resolve_log: super::Log =
            std::sync::Arc::new(|line: &str| log(format!("[Resolve] [SeedHub] {line}")));
        let magnet = sources::seedhub::resolve_magnet(engine, &target, Some(&resolve_log)).await?;
        let hash = hash_from_magnet(&magnet);
        if !magnet.is_empty() && hash.is_none() && !is_cloud_share(&magnet) {
            return Err(RouteError {
                status: 409,
                message: "SeedHub resolution did not return a magnet or supported cloud share link"
                    .into(),
            });
        }
        (magnet, hash, fallback_size)
    } else if link.starts_with("pending:mini4k:") {
        let target = mini4k_target(&link)?;

        let resolve_log: super::Log =
            std::sync::Arc::new(|line: &str| log(format!("[Resolve] [Mini4k] {line}")));
        let magnet = sources::mini4k::resolve_magnet(engine, &target, Some(&resolve_log)).await?;
        if magnet.is_empty() {
            return Err(RouteError {
                status: 500,
                message: "Mini4k resolution failed".into(),
            });
        }

        if !magnet
            .trim_start()
            .as_bytes()
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"magnet:"))
            && !is_cloud_share(&magnet)
        {
            return Err(RouteError {
                status: 500,
                message: "Mini4k resolution did not return a magnet".into(),
            });
        }
        let hash = hash_from_magnet(&magnet);
        (magnet, hash, fallback_size)
    } else {
        let (is_pending, _, message) = describe_pending_link(&link);
        return Err(if is_pending {
            RouteError {
                status: 409,
                message: message.unwrap_or_default(),
            }
        } else {
            RouteError {
                status: 400,
                message: "This link is not a pending:* sentinel and cannot be resolved.".into(),
            }
        });
    };
    match hash {
        Some(hash) if !magnet.is_empty() && !hash.is_empty() => {
            Ok(Resolution { magnet, hash, size })
        }

        None if is_cloud_share(&magnet) => Ok(Resolution {
            magnet,
            hash: String::new(),
            size,
        }),
        _ => Err(RouteError {
            status: 500,
            message: "Resolution returned empty magnet or info hash".into(),
        }),
    }
}

type Pending = SharedFuture<BoxFuture<'static, Result<Value, RouteError>>>;
static ACTIVE: Lazy<Mutex<HashMap<i64, Pending>>> = Lazy::new(|| Mutex::new(HashMap::new()));

struct ResolutionGuard(i64);
impl Drop for ResolutionGuard {
    fn drop(&mut self) {
        ACTIVE.lock().remove(&self.0);
    }
}

async fn resolve_magnet(State(engine): State<Shared>, Path(id): Path<String>) -> Response {
    let Some(torrent_id) = parse_int(&id) else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid torrent ID");
    };

    let pending = {
        let mut active = ACTIVE.lock();
        match active.get(&torrent_id) {
            Some(existing) => existing.clone(),
            None => {
                let engine = engine.clone();
                let handle = tokio::spawn(async move {
                    let _active = ResolutionGuard(torrent_id);
                    resolve_row(&engine, torrent_id).await
                });
                let future: BoxFuture<'static, Result<Value, RouteError>> = async move {
                    handle.await.unwrap_or_else(|e| {
                        Err(RouteError {
                            status: 500,
                            message: e.to_string(),
                        })
                    })
                }
                .boxed();
                let shared = future.shared();
                active.insert(torrent_id, shared.clone());
                shared
            }
        }
    };
    let result = pending.await;
    match result {
        Ok(value) => Json(value).into_response(),
        Err(err) => route_error(&err),
    }
}

async fn resolve_row(engine: &Shared, id: i64) -> Result<Value, RouteError> {
    let torrent = engine
        .db
        .get("SELECT * FROM torrents WHERE id = ?", vec![json!(id)])
        .await?;
    let Some(torrent) = torrent else {
        return Err(RouteError {
            status: 404,
            message: "Torrent not found".into(),
        });
    };
    let link = lower_pending_scheme(
        torrent
            .get("magnet_link")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    if !link.is_empty() && !super::library::is_pending_link(&link) {
        return Ok(
            json!({ "success": true, "merged": false, "resolvedId": id, "torrent": torrent }),
        );
    }

    let link = if link.starts_with('/') {
        format!("pending:alist:{link}")
    } else {
        link
    };
    let resolution = resolve_pending_link(
        engine,
        &link,
        torrent.get("alist_path").and_then(Value::as_str),
        torrent.get("title").and_then(Value::as_str).unwrap_or(""),
        super::util::number_or_zero(torrent.get("size_bytes")),
    )
    .await?;
    Ok(promote_pending_torrent(
        engine,
        id,
        resolution.magnet,
        resolution.hash,
        resolution.size,
    )
    .await?)
}

fn positive_id(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64().filter(|v| *v > 0),
        Value::Null => None,
        other => {
            let text = super::util::js_string(Some(other)).trim().to_string();
            if text.is_empty() || !text.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            text.parse::<i64>()
                .ok()
                .filter(|v| *v > 0 && *v <= 9_007_199_254_740_991)
        }
    }
}

async fn alt_magnets(State(engine): State<Shared>, Path(id): Path<String>) -> Response {
    let Some(torrent_id) = positive_id(&json!(id)) else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid torrent ID");
    };
    match engine
        .db
        .get(
            "SELECT 1 FROM torrents WHERE id = ? LIMIT 1",
            vec![json!(torrent_id)],
        )
        .await
    {
        Ok(None) => json_error(StatusCode::NOT_FOUND, "Torrent not found"),
        Ok(Some(_)) => match get_alt_magnets(&engine, torrent_id).await {
            Ok(alts) => Json(json!({ "alts": alts })).into_response(),
            Err(message) => {
                log(format!("[Alt magnets] Error: {message}"));
                json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to load alternate magnets.",
                )
            }
        },
        Err(message) => {
            log(format!("[Alt magnets] Error: {message}"));
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to load alternate magnets.",
            )
        }
    }
}

async fn resolve_alt(
    State(engine): State<Shared>,
    Path(id): Path<String>,
    body: Option<Json<Value>>,
) -> Response {
    let body = body.map(|Json(b)| b).unwrap_or(Value::Null);
    let Some(mut torrent_id) = positive_id(&json!(id)) else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid torrent ID");
    };
    let pending_link = super::util::str_or_empty(body.get("magnet_link"));
    if !lower_pending_scheme(&pending_link).starts_with("pending:") {
        return json_error(
            StatusCode::BAD_REQUEST,
            "magnet_link must be a pending:* link",
        );
    }
    let result: Result<Response, RouteError> = async {

        let alt_id = body.get("altId").and_then(positive_id);
        let alt = match alt_id {
            Some(alt_id) => engine.db.get("SELECT id AS _altId, torrent_id, magnet_link, info_hash FROM torrent_alt_magnets WHERE id = ?", vec![json!(alt_id)]).await?,
            None => get_alt_magnets(&engine, torrent_id).await?.into_iter().find(|a| a.get("magnet_link").and_then(Value::as_str) == Some(pending_link.as_str())),
        };
        let Some(alt) = alt else { return Ok(json_error(StatusCode::NOT_FOUND, "Alt link not found for this torrent")) };

        if let Some(parent) = alt.get("torrent_id").and_then(Value::as_i64).filter(|v| *v != 0) {
            torrent_id = parent;
        }
        let alt_link = alt.get("magnet_link").and_then(Value::as_str).unwrap_or("");
        if alt_id.is_some() && alt_link.to_lowercase().starts_with("magnet:") {
            return Ok(Json(json!({ "success": true, "magnet_link": alt_link, "info_hash": alt.get("info_hash").cloned().unwrap_or(Value::Null) })).into_response());
        }
        if alt_link != pending_link {
            return Ok(json_error(StatusCode::NOT_FOUND, "Alt link changed. Refresh the results."));
        }
        let parent = engine.db.get("SELECT title FROM torrents WHERE id = ?", vec![json!(torrent_id)]).await?;
        let title = parent.as_ref().and_then(|p| p.get("title")).and_then(Value::as_str).unwrap_or("").to_string();
        let resolution = resolve_pending_link(&engine, &pending_link, None, &title, 0.0).await?;
        if resolution.hash.is_empty() {
            return Ok(json_error(StatusCode::CONFLICT, "This link is a cloud-drive share, not a torrent."));
        }
        let hash = resolution.hash.to_lowercase();
        let stored = alt.get("_altId").and_then(Value::as_i64).or(alt_id);
        let expected_link = pending_link.clone();
        let expected_hash = alt.get("info_hash").cloned().unwrap_or(Value::Null);
        let resolved_link = resolution.magnet.clone();
        let resolved_hash = hash.clone();

        let (saved, applied) = engine.db.write(move |connection| {
            save_resolved_alt(connection, stored, torrent_id, &expected_link, &expected_hash, &resolved_link, &resolved_hash)
        }).await?;
        let Some(saved) = saved else { return Ok(json_error(StatusCode::NOT_FOUND, "Alt link no longer exists. Refresh the results.")); };
        let saved_link = saved.get("magnet_link").and_then(Value::as_str).unwrap_or("");
        if !saved_link.to_ascii_lowercase().starts_with("magnet:") {
            return Ok(json_error(StatusCode::CONFLICT, "Alt link changed. Refresh the results."));
        }

        let stored_hash = saved.get("info_hash").is_some_and(|h| !h.is_null());
        let saved_hash = if applied && saved_link == resolution.magnet && stored_hash { json!(hash) }
            else { saved.get("info_hash").cloned().unwrap_or(Value::Null) };
        Ok(Json(json!({ "success": true, "magnet_link": saved_link, "info_hash": saved_hash })).into_response())
    }
    .await;
    result.unwrap_or_else(|err| route_error(&err))
}

type AltRow = serde_json::Map<String, Value>;

fn save_resolved_alt(
    connection: &mut rusqlite::Connection,
    stored: Option<i64>,
    torrent_id: i64,
    expected_link: &str,
    expected_hash: &Value,
    resolved_link: &str,
    resolved_hash: &str,
) -> rusqlite::Result<(Option<AltRow>, bool)> {
    let transaction =
        connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let current = match stored {
        Some(id) => crate::engine::db::query_rows(&transaction, "SELECT id, torrent_id, magnet_link, info_hash FROM torrent_alt_magnets WHERE id = ?", &[json!(id)])?,
        None => crate::engine::db::query_rows(&transaction, "SELECT id, torrent_id, magnet_link, info_hash FROM torrent_alt_magnets WHERE torrent_id = ? AND magnet_link = ?", &[json!(torrent_id), json!(expected_link)])?,
    }.into_iter().next();
    let Some(current) = current else {
        transaction.commit()?;
        return Ok((None, false));
    };
    if current.get("magnet_link").and_then(Value::as_str) != Some(expected_link)
        || current.get("info_hash").unwrap_or(&Value::Null) != expected_hash
    {
        transaction.commit()?;
        return Ok((Some(current), false));
    }
    let id = current
        .get("id")
        .and_then(Value::as_i64)
        .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    let (_, changes) = crate::engine::db::execute(
        &transaction,
        "UPDATE OR IGNORE torrent_alt_magnets SET magnet_link = ?, info_hash = ? WHERE id = ?",
        &[json!(resolved_link), json!(resolved_hash), json!(id)],
    )?;
    if changes == 0 {
        crate::engine::db::execute(&transaction,
            "UPDATE torrent_alt_magnets SET magnet_link = ?, info_hash = NULL WHERE id = ? AND magnet_link = ? AND info_hash IS ?",
            &[json!(resolved_link), json!(id), json!(expected_link), expected_hash.clone()])?;
    }
    let saved = crate::engine::db::query_rows(
        &transaction,
        "SELECT id, torrent_id, magnet_link, info_hash FROM torrent_alt_magnets WHERE id = ?",
        &[json!(id)],
    )?
    .into_iter()
    .next();
    transaction.commit()?;
    Ok((saved, true))
}

async fn alist_resolve(State(engine): State<Shared>, body: Option<Json<Value>>) -> Response {
    let body = body.map(|Json(b)| b).unwrap_or(Value::Null);
    if !crate::engine::credentials::alist_configured(&engine) {
        return json_error(
            StatusCode::BAD_REQUEST,
            "AList is not configured. Fill ALIST_* values in engine/.env.",
        );
    }
    let Some(file_path) = body
        .get("path")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
    else {
        return json_error(StatusCode::BAD_REQUEST, "Missing alist path");
    };

    if super::util::js_len(&file_path) > 1024 {
        return json_error(StatusCode::BAD_REQUEST, "alist path is too long");
    }
    let title = super::util::str_or_empty(body.get("title"));

    let cached = engine
        .db
        .get(
            "SELECT info_hash, size_bytes FROM torrents
       WHERE (alist_path = ? OR magnet_link = ?)
         AND info_hash IS NOT NULL AND info_hash != ''
         AND (magnet_link IS NULL OR magnet_link NOT LIKE 'pending:alist:%')
       LIMIT 1",
            vec![
                json!(file_path),
                json!(format!("pending:alist:{file_path}")),
            ],
        )
        .await;
    match cached {
        Ok(Some(row)) => {
            let hash = super::util::js_string(row.get("info_hash"));
            let size = row.get("size_bytes").cloned().filter(truthy).unwrap_or(json!(0));
            let magnet = format!("magnet:?xt=urn:btih:{hash}&dn={}&tr=udp://tracker.opentrackr.org:1337/announce&tr=udp://tracker.coppersurfer.tk:6969/announce&tr=udp://tracker.openbittorrent.com:80/announce&tr=open.demonii.com:1337/announce", encode_uri_component(&title));
            Json(json!({ "success": true, "magnet_link": magnet, "info_hash": hash, "size_bytes": size })).into_response()
        }
        Ok(None) => {

            match sources::alist::get_raw_url(&engine, &file_path).await {
                Ok(None) => json_error(StatusCode::NOT_FOUND, "This file is no longer available on AList (moved or removed, and no matching file was found)."),
                Ok(Some(_)) => match sources::alist::resolve_magnet(&engine, &file_path, &title, None).await {
                    Ok(r) => Json(json!({ "success": true, "magnet_link": r.magnet_link, "info_hash": r.info_hash, "size_bytes": r.size_bytes })).into_response(),
                    Err(err) => alist_error(err),
                },
                Err(err) => alist_error(err),
            }
        }
        Err(message) => alist_error(CrawlError::new(message)),
    }
}

fn alist_error(err: CrawlError) -> Response {
    if err.code_is(sources::alist::MISSING_FILE_CODE) {
        log(format!("[AList resolve] Not found: {}", err.message));
        return json_error(
            StatusCode::NOT_FOUND,
            "This file is no longer available on AList.",
        );
    }
    log(format!("[AList resolve] Error message: {}", err.message));
    json_error(StatusCode::INTERNAL_SERVER_ERROR, &alist_error_text(&err))
}

fn alist_error_text(err: &CrawlError) -> String {
    if err.code_is("ECONNRESET") && !err.has_response {
        return "The AList server closed the connection without answering. Try again later.".into();
    }
    err.message.clone()
}

#[test]
fn seedhub_pending_targets() {
    for base in [
        "",
        "https://www.seedhub.cc",
        "https://seedhub.cc",
        "https://sidhub.cc",
    ] {
        let link = format!("pending:seedhub:3:{base}/link_start/?seed_id=3");
        assert_eq!(
            seedhub_target(&link).unwrap(),
            "https://sidhub.cc/link_start/?seed_id=3"
        );
    }
    for base in [
        "http://seedhub.cc",
        "https://sidhub.cc.fake",
        "https://user@sidhub.cc",
        "https://sidhub.cc:8443",
    ] {
        assert!(seedhub_target(&format!("pending:seedhub:3:{base}/x")).is_err());
    }
}
