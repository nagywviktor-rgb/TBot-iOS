use super::plan::{is_cjk_query, translation_input, SourceFilter};
use super::registry;
use crate::engine::credentials::FILMPARSER_SOURCE;
use crate::engine::search::library::translate;
use crate::engine::search::sources;
use crate::engine::search::tmdb::{sanitize_user_text, search_pick, warm_title_identity};
use crate::engine::search::util::truthy;
use crate::engine::search::Log;
use crate::engine::{shared, Shared};
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::future::BoxFuture;
use futures::FutureExt;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

const FILMPARSER_EVERY: Duration = Duration::from_secs(60);

#[derive(Default)]
struct FilmparserPrepared(Mutex<Option<Instant>>);

const WARM_EVERY: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Warmed(Mutex<std::collections::HashMap<&'static str, Instant>>);

fn warm_targets(engine: &Shared) -> Vec<(&'static str, String)> {
    #[allow(unused_mut)]
    let mut targets = vec![
        ("Mini4k", sources::mini4k::origin(engine)),
        ("Torrentela", sources::torrentela::BASE.to_string()),
        ("WatchSoMuch", sources::watchsomuch::BASE.to_string()),
        ("LimeTorrents", sources::limetorrents::origin(engine)),
    ];

    #[cfg(any())]
    if std::env::var("TBOT_LIVE_AUDIT_DIR").is_err() {
        targets.retain(|(_, origin)| origin.starts_with("http://127.0.0.1"));
    }
    targets
}

pub(super) async fn prepare(State(engine): State<Shared>, body: Option<Json<Value>>) -> Response {
    let body = body.map(|Json(body)| body).unwrap_or(Value::Null);
    let text = |key: &str| {
        sanitize_user_text(body.get(key).and_then(Value::as_str).unwrap_or(""))
            .trim()
            .to_string()
    };
    let running = registry(&engine)
        .searches
        .lock()
        .values()
        .any(|search| !search.is_finished() && !search.is_cancelled());
    if running {
        return Json(json!({ "prepared": false })).into_response();
    }
    let parsed = super::parse_query_operators(&text("query"), "All");
    let category = Some(text("category"))
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| "All".into());
    let enabled = Some(text("sources"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "All".into());
    let sources_param =
        SourceFilter::restricted_param(&enabled, parsed.extracted_source.as_deref());
    if sources_param.is_empty() {
        return Json(json!({ "prepared": false })).into_response();
    }
    let pick = body.get("pick").filter(|p| truthy(p)).map(Value::to_string);
    tokio::spawn(prepare_search(
        engine,
        parsed.title_with_year,
        category,
        pick,
        SourceFilter::new(&sources_param),
    ));
    Json(json!({ "prepared": true })).into_response()
}

async fn prepare_search(
    engine: Shared,
    query: String,
    category: String,
    pick: Option<String>,
    filter: SourceFilter,
) {
    let mut work: Vec<BoxFuture<'static, ()>> = Vec::new();
    let clean = query.to_lowercase();
    let long_enough = shared::call("search-query.meetsMinQueryLength", json!([clean]))
        .await
        .map(|v| truthy(&v))
        .unwrap_or(clean.chars().count() >= 2);
    if long_enough {
        let (translate_engine, input, to_english) = (
            engine.clone(),
            translation_input(&query),
            is_cjk_query(&query),
        );
        work.push(
            async move { translate::warm(&translate_engine, &input, to_english).await }.boxed(),
        );
        let pick = search_pick(pick.as_deref(), &query, &category).await;
        let (identity_engine, query) = (engine.clone(), query.clone());
        work.push(
            async move { warm_title_identity(&identity_engine, &query, &pick).await }.boxed(),
        );
    }
    if filter.includes(FILMPARSER_SOURCE) && due(&engine.ext(FilmparserPrepared::default).0) {
        let client = sources::filmparser::default_client(&engine);
        if client.require_account().is_ok() {
            work.push(async move {
                if let Err(err) = client.login(None).await {
                    crate::log::log(format!("[Search Prepare] [{FILMPARSER_SOURCE}] Sign-in before the search failed: {}", err.message));
                }
            }.boxed());
        }
    }
    if filter.includes("Mini4k") {
        let engine = engine.clone();
        let log: Log = Arc::new(|message: &str| {
            crate::log::log(format!("[Search Prepare] [Mini4k] {message}"))
        });
        work.push(async move { sources::mini4k::prepare(&engine, &log).await }.boxed());
    }
    for (source, origin) in warm_targets(&engine) {
        let due = {
            let warmed = engine.ext(Warmed::default);
            let mut warmed = warmed.0.lock();
            let due = filter.includes(source)
                && !warmed
                    .get(source)
                    .is_some_and(|at| at.elapsed() < WARM_EVERY);
            if due {
                warmed.insert(source, Instant::now());
            }
            due
        };
        if due {
            let engine = engine.clone();
            work.push(
                async move {
                    crate::engine::search::http::warm_connection(&engine, source, &origin).await
                }
                .boxed(),
            );
        }
    }
    futures::future::join_all(work).await;
}

fn due(last: &Mutex<Option<Instant>>) -> bool {
    let mut last = last.lock();
    if last.is_some_and(|at| at.elapsed() < FILMPARSER_EVERY) {
        return false;
    }
    *last = Some(Instant::now());
    true
}
