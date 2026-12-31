mod plan;
mod prepare;

mod progress;
mod run;

use super::library::search::parse_query_operators;
use super::library::translate;
use super::library::write::Alias;
use super::routes::{DIRECTION_EN_ZH, DIRECTION_ZH_EN};
use super::task::{CrawlError, Signal};
use super::tmdb::{resolve_title_identity, sanitize_user_text, search_pick};
use super::util::{iso_now, js_string, now_ms, truthy, Row};
use crate::engine::{json_error, shared, Shared};
use crate::log::log;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get as get_route, post};
use axum::{Json, Router};
use indexmap::IndexMap;
use parking_lot::Mutex;
use plan::{
    is_cjk_query, plan_tasks, requested_release_year, translation_input, Keywords, SourceFilter,
    EARLY_SOURCES,
};
use progress::{
    build_merged_holding_items, create_source_state, ensure_source, f64_json,
    finalize_undispatched, num_of, source_snapshot, write_history,
};
use run::{run_task, PlannedTask};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/live-search", get_route(live_search))
        .route("/api/torrents/live", get_route(live_search))
        .route("/api/live-search/cancel", post(cancel))
        .route("/api/live-search/status", get_route(status))
        .route("/api/live-search/prepare", post(prepare::prepare))
}

const MAX_LIVE_SEARCHES: usize = 50;
const MAX_EARLY_CANCELLATIONS: usize = 1000;

const EARLY_CANCELLATION_TTL_MS: i64 = 32 * 60 * 1000;

pub struct SearchState {
    pub query: String,
    pub category: String,
    pub total_tasks: usize,
    pub completed_tasks: usize,
    pub torrents_found: i64,
    pub new_torrents: i64,
    pub is_finished: bool,
    pub is_cancelled: bool,
    pub results_revision: u64,
    pub fetched_hashes: IndexMap<String, ()>,
    pub final_merged_items: Vec<Value>,
    pub sources: IndexMap<String, Row>,
    pub translation_info: Option<Value>,
    pub title_identity: Option<Value>,
    pub alias: Alias,
    pub seen_by_source: HashMap<String, HashSet<String>>,
}

impl SearchState {
    fn new(query: &str, category: &str, sources: IndexMap<String, Row>) -> Self {
        SearchState {
            query: query.to_string(),
            category: category.to_string(),
            total_tasks: 0,
            completed_tasks: 0,
            torrents_found: 0,
            new_torrents: 0,
            is_finished: false,
            is_cancelled: false,
            results_revision: 0,
            fetched_hashes: IndexMap::new(),
            final_merged_items: vec![],
            sources,
            translation_info: None,
            title_identity: None,
            alias: Alias::default(),
            seen_by_source: HashMap::new(),
        }
    }
}

// A retry may reuse only validated pages from the same short-lived search.
// These checkpoints are discarded with its registry entry, never persisted.
#[derive(Default, Clone)]
pub(crate) struct Checkpoints {
    pub alist: Arc<Mutex<super::sources::alist::SearchBudget>>,
    pub lime: HashMap<(String, usize), super::sources::limetorrents::Page>,
    pub seed: HashSet<String>,
}
pub struct SearchObj {
    checkpoints: Arc<Mutex<Checkpoints>>,
    pub(crate) private_scope: Option<String>,
    pub id: String,
    pub state: Mutex<SearchState>,
    pub holding: Arc<Mutex<Vec<Row>>>,
    pub pending: Arc<Mutex<Vec<Row>>>,
    pub abort: Signal,
}

impl SearchObj {
    pub fn is_cancelled(&self) -> bool {
        self.state.lock().is_cancelled
    }

    pub fn is_finished(&self) -> bool {
        self.state.lock().is_finished
    }

    pub async fn held_items(&self, engine: &Shared) -> Result<Vec<Value>, String> {
        let (finals, any) = {
            let state = self.state.lock();
            (
                state.final_merged_items.clone(),
                !state.fetched_hashes.is_empty()
                    || !self.holding.lock().is_empty()
                    || !self.pending.lock().is_empty(),
            )
        };
        if !finals.is_empty() {
            return Ok(finals);
        }
        if any {
            build_merged_holding_items(engine, self).await
        } else {
            Ok(vec![])
        }
    }

    fn stop(&self) -> bool {
        let finished = {
            let mut state = self.state.lock();
            state.is_cancelled = true;
            state.final_merged_items.clear();
            state.fetched_hashes.clear();
            state.is_finished
        };
        self.abort.abort(CrawlError::cancelled());
        self.holding.lock().clear();
        self.pending.lock().clear();
        finished
    }
}

#[derive(Default)]
struct Registry {
    searches: Mutex<IndexMap<String, Arc<SearchObj>>>,

    early_cancellations: Mutex<IndexMap<String, i64>>,
}

fn registry(engine: &Shared) -> Arc<Registry> {
    engine.ext(Registry::default)
}

pub fn get(engine: &Shared, id: &str) -> Option<Arc<SearchObj>> {
    let obj = registry(engine).searches.lock().get(id).cloned()?;
    if obj
        .private_scope
        .as_ref()
        .is_some_and(|s| *s != crate::engine::credentials::alist_scope(engine))
    {
        return None;
    }
    Some(obj)
}

pub(crate) fn invalidate_private(engine: &Shared) {
    super::routes::windows::clear(engine);
    if let Some(registry) = engine.existing_ext::<Registry>() {
        let scope = crate::engine::credentials::alist_scope(engine);
        registry.searches.lock().retain(|_, obj| {
            if obj.private_scope.as_ref().is_some_and(|s| s != &scope) {
                obj.stop();
                false
            } else {
                true
            }
        });
    }
}

fn remove_later(engine: &Shared, obj: &Arc<SearchObj>) {
    let registry = registry(engine);
    let weak = Arc::downgrade(obj);
    let id = obj.id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(5 * 60)).await;
        let mut searches = registry.searches.lock();
        if searches
            .get(&id)
            .is_some_and(|current| weak.upgrade().is_some_and(|w| Arc::ptr_eq(current, &w)))
        {
            searches.shift_remove(&id);
        }
    });
}

async fn live_search(
    State(engine): State<Shared>,
    Query(mut params): Query<HashMap<String, String>>,
) -> Response {
    if params.get("searchId").is_none_or(|s| s.is_empty()) {
        params.insert(
            "searchId".into(),
            format!("auto-{:032x}", rand::random::<u128>()),
        );
    }
    match run_live_search(&engine, params).await {
        Ok(value) => Json(value).into_response(),
        Err(message) => json_error(http::StatusCode::INTERNAL_SERVER_ERROR, &message),
    }
}

// A dropped HTTP future is also a terminal event. Keep already committed rows
// available for the last status read, and fence every outstanding child.
struct SearchGuard<'a>(&'a Shared, Option<Arc<SearchObj>>);
impl Drop for SearchGuard<'_> {
    fn drop(&mut self) {
        let Some(obj) = &self.1 else { return };
        obj.checkpoints.lock().alist = Arc::default();
        let timed_out = obj.abort.reason().code_is("TBOT_CRAWL_DEADLINE");
        obj.abort.abort(CrawlError::cancelled());
        if !obj.is_finished() && !obj.is_cancelled() {
            finish_stopped(self.0, obj, timed_out);
        }
    }
}

fn finish_stopped(engine: &Shared, obj: &Arc<SearchObj>, timed_out: bool) {
    let mut state = obj.state.lock();
    finalize_undispatched(&mut state, |name| {
        format!("{name}: skipped, the search aborted before this source ran.")
    });
    for src in state.sources.values_mut() {
        if matches!(
            src.get("status").and_then(Value::as_str),
            Some("searching" | "queued" | "retrying" | "running" | "waiting")
        ) {
            src.insert("status".into(), json!("failed"));
            src.insert(
                "lastErrorKind".into(),
                json!(if timed_out { "timeout" } else { "failed" }),
            );
            src.insert("timedOut".into(), json!(timed_out));
            src.insert("activeTasks".into(), json!(0));
            src.insert("partial".into(), json!(true));
            src.insert("finishedAt".into(), json!(iso_now()));
        }
    }
    state.is_finished = true;
    drop(state);
    remove_later(engine, obj);
}

async fn run_live_search(
    engine: &Shared,
    params: HashMap<String, String>,
) -> Result<Value, String> {
    let raw_query = sanitize_user_text(params.get("query").map(String::as_str).unwrap_or(""));
    let parsed_query = parse_query_operators(&raw_query, "All");
    let query = parsed_query.title_with_year;
    if query.is_empty() {
        return Ok(
            json!({ "newTorrents": 0, "message": "Query too short", "code":"query_too_short" }),
        );
    }
    let category = {
        let c = sanitize_user_text(params.get("category").map(String::as_str).unwrap_or(""));
        if c.is_empty() {
            "All".to_string()
        } else {
            c
        }
    };
    let selected_pick =
        search_pick(params.get("pick").map(String::as_str), &query, &category).await;
    let clean_query = query.trim().to_lowercase();

    let min_ok = shared::call("search-query.meetsMinQueryLength", json!([clean_query]))
        .await
        .map(|v| truthy(&v))
        .unwrap_or(clean_query.chars().count() >= 2);
    let selected = selected_pick["id"].as_i64().is_some_and(|id| id > 0);
    if !min_ok && !selected {
        return Ok(
            json!({ "newTorrents": 0, "message": "Query too short", "code":"query_too_short" }),
        );
    }
    let enabled = params
        .get("sources")
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("All");
    let sources_param =
        SourceFilter::restricted_param(enabled, parsed_query.extracted_source.as_deref());
    log(format!(
        "[API] Triggering live searches for \"{query}\" (Sources: {sources_param})..."
    ));
    let live_sources: Vec<String> = shared::call("source-catalog.LIVE_SOURCES", json!([]))
        .await?
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let obj = match params.get("searchId").filter(|s| !s.is_empty()) {
        Some(id) => match register(engine, id, &query, &category, &sources_param, &live_sources) {
            Some(obj) => Some(obj),
            None => return Ok(json!({ "newTorrents": 0, "cancelled": true })),
        },
        None => None,
    };

    let _lifetime = SearchGuard(engine, obj.clone());
    if let (Some(obj), Some(previous)) =
        (&obj, params.get("retryOf").and_then(|id| get(engine, id)))
    {
        let prior = previous.state.lock();
        if prior.is_finished
            && !prior.is_cancelled
            && prior.query == query
            && prior.category == category
            && prior
                .sources
                .get(&sources_param)
                .is_some_and(|src| src.get("partial") == Some(&json!(true)))
        {
            let saved = previous.checkpoints.lock();
            let mut next = obj.checkpoints.lock();
            match sources_param.as_str() {
                "LimeTorrents" => next.lime.clone_from(&saved.lime),
                "SeedHub" => next.seed.clone_from(&saved.seed),
                _ => {}
            }
        }
    }
    if sources_param.is_empty() {
        return match obj {
            Some(obj) => finish(engine, &obj, 0).await,
            None => Ok(json!({ "newTorrents": 0 })),
        };
    }

    if let Some(obj) = obj.as_ref().filter(|o| o.is_cancelled()) {
        return finish(engine, obj, 0).await;
    }
    if let Some(obj) = &obj {
        obj.state.lock().title_identity = Some(selected_pick.clone());
    }
    let cjk_input = is_cjk_query(&query);
    let for_translation = translation_input(&query);
    let filter = SourceFilter::new(&sources_param);

    let early: Vec<PlannedTask> = if cjk_input {
        vec![]
    } else {
        let untranslated = Keywords::new(&query, &for_translation, false, None, selected);
        plan_tasks(
            engine,
            &obj,
            &untranslated,
            &filter,
            &category,
            &Value::Null,
        )
        .into_iter()
        .filter(|t| EARLY_SOURCES.contains(&t.name.as_str()))
        .collect()
    };
    let early_count = early.len();
    if let Some(obj) = &obj {
        queue_tasks(obj, &early);
    }
    let early_runs = futures::future::join_all(
        early
            .into_iter()
            .map(|t| run_task(engine.clone(), obj.clone(), t)),
    );
    let other_runs = async {
        let bound = translate::identity_bound(&query, &selected_pick);
        let lookup = async {
            let identity = resolve_title_identity(engine, &query, &selected_pick);
            if bound {
                let identity = identity.await;
                let translation = translate_query(
                    engine,
                    obj.as_ref(),
                    &query,
                    &for_translation,
                    cjk_input,
                    Some(&identity),
                )
                .await;
                (identity, translation)
            } else {
                tokio::join!(
                    identity,
                    translate_query(
                        engine,
                        obj.as_ref(),
                        &query,
                        &for_translation,
                        cjk_input,
                        None
                    )
                )
            }
        };
        // No detached identity fetch survives cancellation of the parent search.
        let (identity, translation) = if let Some(obj) = &obj {
            tokio::select! {
                biased;
                _=obj.abort.cancelled()=>return Vec::new(),
                result=lookup=>result,
            }
        } else {
            lookup.await
        };
        if obj.as_ref().is_some_and(|o| o.is_cancelled()) {
            return Vec::new();
        }
        let keywords = Keywords::new(
            &query,
            &for_translation,
            cjk_input,
            translation.as_deref(),
            selected,
        );
        let title_identity = if truthy(&identity) {
            identity
        } else {
            selected_pick.clone()
        };
        let release_year = if bound {
            title_identity["year"]
                .as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .filter(|n| (1800..=2200).contains(n))
                .map(Value::from)
        } else {
            requested_release_year(&query, &for_translation, cjk_input, translation.is_some())
        };
        if let Some(obj) = &obj {
            let mut state = obj.state.lock();
            state.results_revision += 1;
            state.title_identity = Some(title_identity.clone());
            state.alias = Alias {
                release_year: keywords.original_query.as_ref().and(release_year),
                original_query: keywords.original_query.clone(),
            };
        }
        let listing_filter = json!({
            "query": query,
            "category": category,
            "englishQuery": keywords.english_source_query,
            "chineseQuery": keywords.chinese_source_query,
            "translation": obj.as_ref().and_then(|o| o.state.lock().translation_info.clone()).unwrap_or(Value::Null),
            "exactPickMeta": title_identity,

            "lessCertain": true,
        });
        let mut tasks = plan_tasks(engine, &obj, &keywords, &filter, &category, &listing_filter);
        if !cjk_input {
            tasks.retain(|t| !EARLY_SOURCES.contains(&t.name.as_str()));
        }
        if let Some(obj) = &obj {
            queue_tasks(obj, &tasks);
            all_queued(obj, early_count + tasks.len(), &query);
        }
        futures::future::join_all(
            tasks
                .into_iter()
                .map(|t| run_task(engine.clone(), obj.clone(), t)),
        )
        .await
    };

    let (early_saved, other_saved) = futures::join!(early_runs, other_runs);
    let new_torrents: i64 = early_saved
        .iter()
        .chain(&other_saved)
        .map(|n| *n as i64)
        .sum();
    match &obj {
        Some(obj) => finish(engine, obj, new_torrents).await,
        None => Ok(json!({ "newTorrents": new_torrents })),
    }
}

fn register(
    engine: &Shared,
    id: &str,
    query: &str,
    category: &str,
    sources_param: &str,
    live_sources: &[String],
) -> Option<Arc<SearchObj>> {
    let registry = registry(engine);
    let mut searches = registry.searches.lock();
    {
        let mut cancelled = registry.early_cancellations.lock();
        let now = now_ms();
        cancelled.retain(|_, at| now - *at < EARLY_CANCELLATION_TTL_MS);
        if cancelled.contains_key(id) || searches.contains_key(id) {
            return None;
        }
    }
    if searches.len() >= MAX_LIVE_SEARCHES {
        let key = searches
            .iter()
            .find(|(_, s)| s.is_finished())
            .map(|(k, _)| k.clone())
            .or_else(|| searches.keys().next().cloned());
        if let Some(evicted) = key.and_then(|key| searches.shift_remove(&key)) {
            if !evicted.is_finished() {
                evicted.stop();
            }
        }
    }

    let requested: Vec<String> = if sources_param == "All" {
        live_sources.to_vec()
    } else {
        sources_param
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                if s.eq_ignore_ascii_case("bitsearch") {
                    "BitSearch API".to_string()
                } else {
                    s.to_string()
                }
            })
            .collect()
    };
    let mut sources = IndexMap::new();
    for r in requested {
        if let Some(canonical) = live_sources
            .iter()
            .find(|n| n.to_lowercase() == r.to_lowercase())
        {
            sources
                .entry(canonical.clone())
                .or_insert_with(create_source_state);
        }
    }
    let obj = Arc::new(SearchObj {
        checkpoints: Arc::default(),
        private_scope: sources
            .contains_key("AList")
            .then(|| crate::engine::credentials::alist_scope(engine)),
        id: id.to_string(),
        state: Mutex::new(SearchState::new(query, category, sources)),
        holding: Arc::default(),
        pending: Arc::default(),
        abort: super::task::current_signal()
            .map(|s| s.child())
            .unwrap_or_default(),
    });
    searches.insert(id.to_string(), obj.clone());
    Some(obj)
}

async fn translate_query(
    engine: &Shared,
    obj: Option<&Arc<SearchObj>>,
    query: &str,
    for_translation: &str,
    cjk_input: bool,
    selected: Option<&Value>,
) -> Option<String> {
    let signal = obj.map(|o| &o.abort);
    if signal.is_some_and(|s| s.aborted()) {
        return None;
    }

    if selected.is_none() {
        let warm_wait = tokio::time::timeout(
            std::time::Duration::from_secs(4),
            translate::warm_finished(for_translation),
        );
        if let Some(signal) = signal {
            tokio::select! {
                biased;
                _ = signal.cancelled() => return None,
                _ = warm_wait => {}
            }
        } else {
            let _ = warm_wait.await;
        }
    }
    let direction = if cjk_input {
        DIRECTION_ZH_EN
    } else {
        DIRECTION_EN_ZH
    };
    let lookup = async {
        if let Some(identity) = selected {
            return translate::picked_translation(identity, cjk_input);
        }
        if cjk_input {
            translate::english_translation(engine, for_translation).await
        } else {
            translate::chinese_translation(engine, for_translation).await
        }
    };
    let translation = if let Some(signal) = signal {
        if signal.aborted() {
            return None;
        }
        tokio::select! {
            biased;
            _ = signal.cancelled() => return None,
            result = lookup => result,
        }
    } else {
        lookup.await
    };
    if let Some(obj) = obj {
        let mut state = obj.state.lock();
        if state.is_cancelled {
            return None;
        }
        state.results_revision += 1;
        state.translation_info = Some(match &translation {
            Some(translated) if translated != query => {
                json!({ "original": for_translation, "translated": translated, "direction": direction, "source": translate::translation_source(for_translation).unwrap_or_else(|| "tmdb".into()) })
            }
            _ => {
                let mut info = json!({ "original": for_translation, "translated": null, "direction": "direct", "source": "direct" });
                if !translate::translation_available(engine) {
                    info["degraded"] = json!(true);
                }
                info
            }
        });
    }
    translation
}

fn queue_tasks(obj: &SearchObj, tasks: &[PlannedTask]) {
    let mut state = obj.state.lock();
    for t in tasks {
        let src = ensure_source(&mut state, &t.name);
        if !truthy(src.get("queuedAt").unwrap_or(&Value::Null)) {
            src.insert("queuedAt".into(), json!(iso_now()));
        }
        let active = num_of(src, "activeTasks") + 1.0;
        let count = num_of(src, "taskCount") + 1.0;
        src.insert("activeTasks".into(), f64_json(active));
        src.insert("taskCount".into(), f64_json(count));
    }
}

fn all_queued(obj: &SearchObj, total: usize, query: &str) {
    let mut state = obj.state.lock();
    state.total_tasks = total;
    finalize_undispatched(&mut state, |name| {
        format!("{name}: skipped because no usable search keyword was available for \"{query}\" (translation unavailable).")
    });
}

async fn finish(engine: &Shared, obj: &Arc<SearchObj>, new_torrents: i64) -> Result<Value, String> {
    let cancelled = || {
        registry(engine).searches.lock().shift_remove(&obj.id);
        Ok(json!({ "newTorrents": 0, "cancelled": true }))
    };
    if obj.is_cancelled() {
        return cancelled();
    }

    let merged = build_merged_holding_items(engine, obj).await;
    {
        let mut state = obj.state.lock();
        if state.is_cancelled {
            drop(state);
            return cancelled();
        }
        state.final_merged_items = merged?;
        state.results_revision += 1;

        finalize_undispatched(&mut state, |name| {
            format!("{name}: skipped, no search was dispatched for this source.")
        });
        state.is_finished = true;
        state.completed_tasks = state.total_tasks;
        state.new_torrents = new_torrents;
    }
    write_history(engine, obj);

    let release = {
        let mut state = obj.state.lock();
        let release = !state.final_merged_items.is_empty();
        if release {
            state.fetched_hashes = IndexMap::new();
        }
        release
    };
    if release {
        *obj.holding.lock() = Vec::new();
    }
    remove_later(engine, obj);
    Ok(json!({ "newTorrents": new_torrents }))
}

async fn cancel(
    State(engine): State<Shared>,
    Query(params): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Response {
    let id = params
        .get("searchId")
        .filter(|s| !s.is_empty())
        .cloned()
        .or_else(|| {
            body.as_ref()
                .and_then(|Json(b)| b.get("searchId"))
                .filter(|v| truthy(v))
                .map(|v| js_string(Some(v)))
        });
    if let Some(id) = id {
        let obj = {
            let registry = registry(&engine);
            let searches = registry.searches.lock();
            let obj = searches.get(&id).cloned();
            if obj.is_none() {
                let mut cancelled = registry.early_cancellations.lock();
                let now = now_ms();
                cancelled.retain(|_, at| now - *at < EARLY_CANCELLATION_TTL_MS);
                cancelled.shift_remove(&id);
                cancelled.insert(id.clone(), now);
                while cancelled.len() > MAX_EARLY_CANCELLATIONS {
                    cancelled.shift_remove_index(0);
                }
            }
            obj
        };

        if obj.is_some_and(|obj| obj.stop()) {
            registry(&engine).searches.lock().shift_remove(&id);
        }
    }
    Json(json!({ "cancelled": true })).into_response()
}

fn mini4k_prefetch_items(obj: &SearchObj, state: &SearchState) -> Vec<Value> {
    let ready = state.sources.get("Mini4k").is_some_and(|src| {
        num_of(src, "activeTasks") <= 0.0 && src.get("finishedAt").is_some_and(truthy)
    });
    if !ready || state.is_cancelled {
        return vec![];
    }

    let rows = obj
        .pending
        .lock()
        .iter()
        .cloned()
        .map(Value::Object)
        .collect::<Vec<_>>();
    let mut seen = HashSet::new();
    let mut items: Vec<Value> = rows
        .into_iter()
        .filter(|row| {
            row.get("source").and_then(Value::as_str).is_some_and(|s| {
                s.split(',')
                    .any(|s| s.trim().eq_ignore_ascii_case("Mini4k"))
            }) && row
                .get("id")
                .and_then(Value::as_i64)
                .is_some_and(|id| id > 0)
                && row
                    .get("title")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
                && super::util::number_or_zero(row.get("size_bytes")) > 0.0
        })
        .collect();
    items.sort_by(|a, b| {
        super::util::number_or_zero(b.get("size_bytes"))
            .total_cmp(&super::util::number_or_zero(a.get("size_bytes")))
    });
    items.retain(|row| seen.insert(row["id"].as_i64().unwrap()));
    items.truncate(8);
    items
}

async fn status(
    State(engine): State<Shared>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let obj = params
        .get("searchId")
        .filter(|s| !s.is_empty())
        .and_then(|id| get(&engine, id));
    let Some(obj) = obj.filter(|o| !o.is_cancelled()) else {
        return Json(json!({ "completed": true, "progress": 100, "torrentsFound": 0, "newTorrents": 0, "sources": {} })).into_response();
    };
    let state = obj.state.lock();
    let progress = if state.total_tasks > 0 {
        ((state.completed_tasks as f64 / state.total_tasks as f64) * 100.0).round() as i64
    } else {
        0
    };
    let sources: Map<String, Value> = state
        .sources
        .iter()
        .map(|(name, src)| (name.clone(), source_snapshot(src)))
        .collect();
    Json(json!({
        "completed": state.is_finished,
        "progress": progress,
        "torrentsFound": state.torrents_found,
        "newTorrents": state.new_torrents,
        "sources": sources,
        "resultsRevision":state.results_revision,
        "mini4kPrefetch": if params.get("compact").is_some_and(|s|s=="1"){Vec::new()}else{mini4k_prefetch_items(&obj, &state)},
        "translationInfo": state.translation_info.clone().unwrap_or(Value::Null),
        "titleIdentity": state.title_identity.clone().filter(truthy).unwrap_or(Value::Null),
    }))
    .into_response()
}
