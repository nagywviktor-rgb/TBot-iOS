use super::library::links::promote_pending_torrent;
use super::library::search::{
    canonicalize_category, canonicalize_timeframe, parse_query_operators, ParsedQuery, SearchParams,
};
use super::library::translate;
use super::live;
use super::sources;
use super::task::CrawlError;
use super::titles::clean_title_for_poster_lookup;
use super::tmdb::{resolve_title_identity, sanitize_user_text, search_pick};
use super::util::{has_cjk, parse_int, sha1_hex, truthy};
use crate::engine::{json_error, shared, Shared};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::future::{BoxFuture, FutureExt, Shared as SharedFuture};
use http::StatusCode;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub(crate) mod windows;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/torrents", get(torrents))
        .route("/api/torrents/{id}/resolve-magnet", post(resolve_magnet))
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

pub const DIRECTION_ZH_EN: &str = "zh→en";
pub const DIRECTION_EN_ZH: &str = "en→zh";

const LEGACY_FIRST_PAGE: i64 = 5000;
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
    shared::blocking(move || {
        let mut merger = tbot_native_shared::resources::identity::ReleaseMerger::default();
        merger.append(rows)?;
        Ok(merger.finish())
    })
    .await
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
    let target = DEDUP_MAX_RAW_SCAN.min(params.offset + params.limit);
    if params.offset >= DEDUP_MAX_RAW_SCAN {
        return Ok(Page {
            items: vec![],
            total: DEDUP_MAX_RAW_SCAN,
            total_is_estimate: true,
            has_more: false,
            scan_limited: true,
        });
    }
    let mut merged = tbot_native_shared::resources::identity::ReleaseMerger::default();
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

        let rows = scan.next_chunk(want).await?;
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
        let accepted = relevant(releases, &params.filter_options).await?;

        merged = shared::blocking(move || {
            merged.append(accepted)?;
            Ok(merged)
        })
        .await?;
    }
    drop(scan);
    let mut merged = shared::blocking(move || Ok(merged.finish())).await?;
    let total = merged.len() as i64;
    let start = (params.offset as usize).min(merged.len());
    let end = (target as usize).min(merged.len()).max(start);
    merged.truncate(end);
    Ok(Page {
        items: merged.drain(start..).collect(),
        total,
        total_is_estimate: !exhausted,
        scan_limited: (!exhausted && raw_offset >= DEDUP_MAX_RAW_SCAN)
            || (target >= DEDUP_MAX_RAW_SCAN && total > target),
        has_more: total > target && target < DEDUP_MAX_RAW_SCAN,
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
    match torrents_inner(&engine, &params).await {
        Ok(value) => no_cache(Json(value).into_response()),
        Err(_) => no_cache(json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Search failed. See the server log for details.",
        )),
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
    let work = torrents_from(engine, &engine.db, params);
    if params.contains_key("searchId") {
        translate::cache_only(work).await
    } else {
        work.await
    }
}

pub(crate) async fn torrents_from(
    engine: &Shared,
    db: &std::sync::Arc<crate::engine::db::Db>,
    params: &Params,
) -> Result<Value, String> {
    let private_scope = crate::engine::credentials::alist_scope(engine);
    let grouped = param(params, "grouped") == "1";
    let group_limit = clamp_limit(param(params, "limit")).min(200) as usize;
    if grouped && params.contains_key("cursor") {
        let response = windows::next(engine, params, &private_scope, group_limit);
        if private_scope != crate::engine::credentials::alist_scope(engine) {
            return Ok(json!({"stale":true}));
        }
        return Ok(response);
    }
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
    let offset = if grouped {
        0
    } else {
        clamp_offset(param(params, "offset"))
    };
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
    let live_metadata = live_search.as_ref().and_then(|obj| {
        let state = obj.state.lock();
        (!state.is_cancelled && state.query == title_query && state.category == category).then(
            || {
                (
                    state.title_identity.clone().unwrap_or(Value::Null),
                    state.translation_info.clone().unwrap_or(Value::Null),
                )
            },
        )
    });
    let identity_future = async {
        if let Some((identity, _)) = &live_metadata {
            return identity.clone();
        }
        if title_query.is_empty() {
            Value::Null
        } else {
            resolve_title_identity(engine, &title_query, &selected_pick).await
        }
    };
    let bound = translate::identity_bound(&title_query, &selected_pick);
    let translation_future = async {
        if let Some((_, translation)) = &live_metadata {
            return (
                translation.clone(),
                translation
                    .get("degraded")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            );
        }
        let mut info = Value::Null;
        let mut degraded = false;
        if !bound && title_query.trim().chars().count() >= 2 {
            info = translation_info(engine, &title_query).await;

            if info.is_null() && !translate::translation_available(engine) {
                degraded = true;
            }
        }
        (info, degraded)
    };

    let (identity, (mut translation, degraded)) = tokio::join!(identity_future, translation_future);
    if bound && translation.is_null() {
        let cjk = has_cjk(&title_query);
        if let Some(t) = translate::picked_translation(&identity, cjk) {
            translation = json!({"original":title_query,"translated":t,"direction":if cjk {DIRECTION_ZH_EN}else{DIRECTION_EN_ZH},"source":"tmdb"});
        }
    }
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
    let live_only = grouped && param(params, "liveOnly") == "1";
    let mut page = if live_only {
        if live_metadata.is_none() {
            return Ok(json!({"stale":true}));
        }
        Page {
            items: vec![],
            total: 0,
            total_is_estimate: false,
            has_more: false,
            scan_limited: false,
        }
    } else {
        fetch_deduped_page_from(
            engine,
            db,
            &SearchParams {
                limit: if grouped {
                    DEDUP_MAX_RAW_SCAN
                } else if all_cached {
                    LEGACY_FIRST_PAGE
                } else {
                    limit
                },
                ..search.clone()
            },
        )
        .await?
    };
    let cached_has_more = !all_cached && page.has_more;
    let mut prepared = false;

    if let Some(live) = live_search.as_ref().filter(|_| live_metadata.is_some()) {
        if !live.is_cancelled() && offset == 0 {
            let held = live.held_items(engine).await?;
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
                let items = relevant(merged, &filter_options).await?;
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
    if grouped {
        if live_search.as_ref().is_some_and(|obj| obj.is_cancelled())
            || private_scope != crate::engine::credentials::alist_scope(engine)
        {
            return Ok(json!({"stale":true}));
        }
        let response = windows::first(
            engine,
            params,
            &private_scope,
            response_items,
            group_limit,
            page.scan_limited,
            live_search.as_ref().is_some_and(|l| l.is_finished()),
        );
        if private_scope != crate::engine::credentials::alist_scope(engine) {
            return Ok(json!({"stale":true}));
        }
        return Ok(response);
    }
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

    let answer = json!({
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
        "mini4kTeacherHints": [],
        "mini4kStackPatterns": [],
    });

    if private_scope != crate::engine::credentials::alist_scope(engine) {
        return Err("The AList account changed. Refresh this search.".into());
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
            status: match err.code.as_deref() {
                Some("TBOT_CANCELLED") => 499,
                Some("TBOT_MISSING_LINK") => 422,
                Some(sources::mini4k::LOGIN_REQUIRED) => 401,
                _ => 500,
            },
            message: err.message,
        }
    }
}

impl From<String> for RouteError {
    fn from(_: String) -> Self {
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
    if let Some(hash) = super::crawl_utils::magnet_btih(trimmed) {
        return Some(hash);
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

enum PendingSite {
    SeedHub,
    Mini4k,
}

impl PendingSite {
    fn target(self, link: &str) -> Result<String, RouteError> {
        // SeedHub stores an extra subject ID before the encoded link.
        let (prefix, host, message) = match self {
            Self::SeedHub => (3, "sidhub.cc", "Invalid SeedHub redirect URL"),
            Self::Mini4k => (2, "mini4k.io", "Invalid Mini4k torrent URL"),
        };
        let invalid = || RouteError {
            status: 500,
            message: message.into(),
        };
        let raw = link.splitn(prefix + 1, ':').nth(prefix).unwrap_or_default();
        let decoded = super::util::decode_uri_component(raw).ok_or_else(|| RouteError {
            status: 500,
            message: "URI malformed".into(),
        })?;
        if decoded.starts_with("//") {
            return Err(invalid());
        }
        let url = if decoded.starts_with('/') {
            format!("https://{host}{decoded}")
        } else {
            decoded
        };
        let mut parsed = url::Url::parse(&url).map_err(|_| invalid())?;
        // Saved SeedHub rows can predate the domain move.
        if matches!(self, Self::SeedHub)
            && matches!(parsed.host_str(), Some("www.seedhub.cc" | "seedhub.cc"))
        {
            parsed.set_host(Some(host)).map_err(|_| invalid())?;
        }
        if parsed.scheme() != "https"
            || parsed.host_str() != Some(host)
            || parsed.port().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || (matches!(self, Self::Mini4k) && !parsed.path().starts_with("/torrents/"))
        {
            return Err(invalid());
        }
        Ok(parsed.into())
    }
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
        let target = PendingSite::SeedHub.target(&link)?;
        let magnet = sources::seedhub::resolve_magnet(engine, &target).await?;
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
        let target = PendingSite::Mini4k.target(&link)?;
        let magnet = sources::mini4k::resolve_magnet(engine, &target).await?;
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
type ResolutionKey = (i64, String);
#[derive(Default)]
struct Active(Mutex<HashMap<ResolutionKey, Pending>>);

struct ResolutionGuard(Arc<Active>, ResolutionKey);
impl Drop for ResolutionGuard {
    fn drop(&mut self) {
        self.0 .0.lock().remove(&self.1);
    }
}

async fn resolve_magnet(State(engine): State<Shared>, Path(id): Path<String>) -> Response {
    let Some(torrent_id) = id.parse::<i64>().ok().filter(|id| *id > 0) else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid torrent ID");
    };

    let scope = crate::engine::credentials::alist_scope(&engine);
    let key = (torrent_id, scope.clone());
    let registry = engine.ext(Active::default);
    let pending = {
        let mut active = registry.0.lock();
        match active.get(&key) {
            Some(existing) => existing.clone(),
            None => {
                let engine = engine.clone();
                let guard = ResolutionGuard(registry.clone(), key.clone());
                let handle = tokio::spawn(async move {
                    let _active = guard;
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
                active.insert(key, shared.clone());
                shared
            }
        }
    };
    let result = pending.await;
    if crate::engine::credentials::alist_scope(&engine) != scope {
        return json_error(
            StatusCode::CONFLICT,
            "The account changed. Refresh Sources.",
        );
    }
    match result {
        Ok(value) => Json(value).into_response(),
        Err(err) => route_error(&err),
    }
}

async fn resolve_row(engine: &Shared, requested: i64) -> Result<Value, RouteError> {
    let torrent = engine
        .db
        .get(
            "SELECT * FROM torrents WHERE id = ?",
            vec![json!(requested)],
        )
        .await?;
    let torrent = match torrent {
        Some(row) => Some(row),
        None => {
            engine
                .db
                .write(move |writer| super::library::links::current_torrent(writer, requested))
                .await?
        }
    };
    let scope = crate::engine::credentials::alist_scope(engine);
    let torrent = torrent
        .filter(|row| sources::alist::visible(row, &scope))
        .ok_or_else(|| RouteError {
            status: 404,
            message: "This result is no longer available. Search again for updated sources.".into(),
        })?;
    let id = torrent["id"].as_i64().ok_or_else(|| RouteError {
        status: 500,
        message: "Invalid release ID.".into(),
    })?;
    let link = lower_pending_scheme(
        torrent
            .get("magnet_link")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    if !link.is_empty() && !super::library::is_pending_link(&link) {
        return Ok(
            json!({ "success": true, "merged": id != requested, "resolvedId": id, "torrent": torrent }),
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
    // A private download must never enrich or alias a public row sharing the same BTIH.
    if link.starts_with("pending:alist:") {
        let mut item = torrent;
        item.insert("magnet_link".into(), json!(resolution.magnet));
        item.insert("info_hash".into(), json!(resolution.hash));
        return Ok(json!({"success":true,"merged":false,"resolvedId":id,"torrent":item}));
    }
    Ok(promote_pending_torrent(
        engine,
        id,
        resolution.magnet,
        resolution.hash,
        resolution.size,
    )
    .await?)
}

#[cfg(test)]
#[tokio::test]
async fn cached_release_reopens_after_merge_and_honors_visibility() {
    use crate::engine::fixture;
    let engine = fixture::engine().await;
    let hash = "0123456789abcdef0123456789abcdef01234567";
    let link = format!("magnet:?xt=urn:btih:{hash}");
    engine.db.run(
        "INSERT INTO torrents(id,title,source,magnet_link,info_hash,size_bytes) VALUES
         (81,'Same title','Mini4k','pending:mini4k:/torrents/81',NULL,64000),
         (82,'Same title','SeedHub',?1,?2,64000),
         (83,'Same title','SeedHub','magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',NULL,64000)",
        vec![json!(link),json!(hash)],
    ).await.unwrap();
    let path = "/api/torrents/81/resolve-magnet";
    // Also simulate a second resolver completing after the duplicate was removed.
    for _ in 0..2 {
        let result = promote_pending_torrent(&engine, 81, link.clone(), hash.into(), 64000.0)
            .await
            .unwrap();
        assert_eq!(result["resolvedId"], 82);
        assert_eq!(result["merged"], true);
        let (status, body) = fixture::call(&engine, path, Some(json!({}))).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["resolvedId"], 82);
        assert_eq!(body["torrent"]["magnet_link"], link);
    }
    engine
        .db
        .run("UPDATE torrents SET source='AList' WHERE id=82", vec![])
        .await
        .unwrap();
    assert!(
        promote_pending_torrent(&engine, 81, link, hash.into(), 64000.0)
            .await
            .is_err()
    );
    assert_eq!(fixture::call(&engine, path, Some(json!({}))).await.0, 404);
    engine
        .db
        .run("DELETE FROM torrents WHERE id=82", vec![])
        .await
        .unwrap();
    assert_eq!(fixture::call(&engine, path, Some(json!({}))).await.0, 404);
    fixture::close(engine).await;
}

#[test]
fn link_identity_agrees_during_ingest_and_resolution() {
    let hash = "0123456789abcdef0123456789abcdef01234567";
    let first = format!("xt=urn:btih:{hash}");
    let wrong = "ab".repeat(20);
    for bad in [
        format!("magnet:?dn={first}"),
        format!("magnet:?dn=foo?{first}"),
        format!("magnet:?{first}&xt=urn:btih:{wrong}"),
        format!("magnet:?xt=urn:btih:{}", &hash[..37]),
        format!("magnet:?dn=foo#&{first}"),
    ] {
        assert!(hash_from_magnet(&bad).is_none(), "{bad}");
        assert!(sources::runtime::info_hash(&bad).is_empty());
        assert!(super::library::sanitize_magnet_link(Some(&json!(bad))).is_none());
        assert!(
            tbot_native_shared::resources::identity::keys(&json!({"magnet_link":bad})).is_empty()
        );
    }
    let good = format!("magnet:?xt=urn%3Abtih%3A{hash}&dn=Example");
    assert_eq!(hash_from_magnet(&good).as_deref(), Some(hash));
    assert_eq!(sources::runtime::info_hash(&good), hash);
    let v2 = format!("magnet:?xt=urn:btmh:1220{}", "ab".repeat(32));
    assert_eq!(
        super::library::sanitize_magnet_link(Some(&json!(v2))),
        Some(v2)
    );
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
            PendingSite::SeedHub.target(&link).unwrap(),
            "https://sidhub.cc/link_start/?seed_id=3"
        );
    }
    for base in [
        "http://seedhub.cc",
        "https://sidhub.cc.fake",
        "https://user@sidhub.cc",
        "https://sidhub.cc:8443",
    ] {
        assert!(PendingSite::SeedHub
            .target(&format!("pending:seedhub:3:{base}/x"))
            .is_err());
    }
}

#[test]
fn mini4k_login_requires_a_distinct_recovery_action() {
    let login = CrawlError::new("Account required").code(sources::mini4k::LOGIN_REQUIRED);
    assert_eq!(RouteError::from(login).status, 401);
    assert_ne!(
        RouteError::from(CrawlError::new("Verification required")).status,
        401
    );
}

#[test]
fn mini4k_pending_targets() {
    for path in [
        "/torrents/1",
        "https://mini4k.io/torrents/1",
        "%2Ftorrents%2F1",
    ] {
        assert_eq!(
            PendingSite::Mini4k
                .target(&format!("pending:mini4k:{path}"))
                .unwrap(),
            "https://mini4k.io/torrents/1"
        );
    }
    for path in [
        "/movies/1",
        "//mini4k.io/torrents/1",
        "https://sidhub.cc/torrents/1",
        "https://u@mini4k.io/torrents/1",
        "http://mini4k.io/torrents/1",
    ] {
        let err = PendingSite::Mini4k
            .target(&format!("pending:mini4k:{path}"))
            .unwrap_err();
        assert_eq!(
            (err.status, err.message.as_str()),
            (500, "Invalid Mini4k torrent URL")
        );
    }
}
