use super::{artwork, Failure, FileStore, RequestFn, Service};
use crate::engine::jsv::{self, truthy};
use crate::engine::tmdb::{self, FetchError, Query};
use crate::engine::{credentials, Shared};
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::Local;
use futures::future::{BoxFuture, FutureExt, Shared as SharedFuture};
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

type ImageFetch = SharedFuture<BoxFuture<'static, Result<(Bytes, String), ()>>>;

pub(super) struct Discovery {
    service: Arc<Service>,
    artwork_queue: Arc<Semaphore>,
    backdrop_queue: Arc<Semaphore>,
    detail_artwork_queue: Arc<Semaphore>,
    pub(super) disk: super::disk::DiskCache,
    pub(super) images: Mutex<ImageCache>,
    pub(super) image_pending: Mutex<HashMap<String, ImageFetch>>,
}

#[derive(Default)]
pub(super) struct ImageCache {
    pub(super) items: IndexMap<String, (Bytes, String)>,
    pub(super) bytes: usize,
}

impl ImageCache {
    pub(super) fn get(&mut self, key: &str) -> Option<(Bytes, String)> {
        let item = self.items.shift_remove(key);
        if let Some(item) = &item {
            self.items.insert(key.to_string(), item.clone());
        }
        item
    }

    pub(super) fn insert(&mut self, key: String, value: (Bytes, String)) {
        if let Some((old, _)) = self.items.shift_remove(&key) {
            self.bytes = self.bytes.saturating_sub(old.len());
        }
        self.bytes = self.bytes.saturating_add(value.0.len());
        self.items.insert(key, value);
        while self.bytes > IMAGE_CACHE_BYTES && self.items.len() > 1 {
            let Some((_, (old, _))) = self.items.shift_remove_index(0) else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(old.len());
        }
    }
}

pub(super) fn foreground_request(endpoint: &str, query: &Map<String, Value>) -> bool {
    query.contains_key("append_to_response")
        && crate::re!(r"^/(?:movie|tv|person)/[0-9]+$").is_match(endpoint)
}

fn tmdb_request(engine: Shared, queue: Arc<Semaphore>, background: Arc<Semaphore>) -> RequestFn {
    // The service lives inside the engine. Do not retain the engine via
    // its metadata request closure, even when a cache watcher is active.
    let engine = Arc::downgrade(&engine);
    Arc::new(move |endpoint: String, query: Map<String, Value>| {
        let engine = engine.clone();
        let queue = queue.clone();
        let background = background.clone();
        async move {
            let _background = if foreground_request(&endpoint, &query) {
                None
            } else {
                Some(
                    background
                        .acquire_owned()
                        .await
                        .map_err(|_| Failure::new(503, "TBot is closing."))?,
                )
            };
            let _slot = queue
                .acquire_owned()
                .await
                .map_err(|_| Failure::new(503, "TBot is closing."))?;
            let engine = engine
                .upgrade()
                .ok_or_else(|| Failure::new(503, "TBot is closing."))?;
            let token = credentials::tmdb_read_token(&engine);
            if token.is_empty() {
                return Err(Failure::new(
                    428,
                    "Connect TMDB in Settings to browse Discovery.",
                ));
            }
            tmdb::fetch(
                &engine,
                super::super::breaker::Scope::Discovery,
                &endpoint,
                &query,
                &token,
                Duration::from_secs(10),
            )
            .await
            .map_err(|error| match error {
                FetchError::Status(401) => {
                    Failure::new(401, "TMDB rejected the saved token. Update it in Settings.")
                }
                FetchError::Status(404) => Failure::new(
                    404,
                    format!(
                        "This {} is no longer available on TMDB.",
                        if endpoint.starts_with("/person/") {
                            "actor"
                        } else {
                            "title"
                        }
                    ),
                ),
                _ => Failure::new(
                    503,
                    "TMDB could not be reached. Check your connection or proxy and retry.",
                ),
            })
        }
        .boxed()
    })
}

pub(super) fn state(engine: &Shared) -> Arc<Discovery> {
    if let Some(state) = engine.existing_ext::<Discovery>() {
        return state;
    }
    // Subscribe before entering ext(), which holds the extension map lock.
    let mut changes = credentials::subscribe(engine);
    engine.ext(|| {
        let metadata_queue = Arc::new(Semaphore::new(4));
        let background_queue = Arc::new(Semaphore::new(3));
        let store = Arc::new(FileStore::new(engine.paths.data.join("discovery.json")));
        let disk = super::disk::DiskCache::new(engine.paths.data.join("discovery-cache.sqlite"));
        let service = Service::with_disk(
            tmdb_request(engine.clone(), metadata_queue, background_queue),
            store,
            Arc::new(Local::now),
            disk.clone(),
        );
        let service = Service::with_watch_file(service, engine.paths.data.join("likes-watch.json"));

        let watcher = Arc::downgrade(&service);
        tokio::spawn(async move {
            loop {
                match changes.recv().await {
                    Ok(id) if id == "tmdb" => {}
                    Ok(_) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => break,
                }
                let Some(watcher) = watcher.upgrade() else {
                    break;
                };
                watcher.clear();
            }
        });
        Discovery {
            service,

            artwork_queue: Arc::new(Semaphore::new(6)),
            backdrop_queue: Arc::new(Semaphore::new(2)),
            detail_artwork_queue: Arc::new(Semaphore::new(DETAIL_ARTWORK_SLOTS)),
            disk,
            images: Mutex::new(ImageCache::default()),
            image_pending: Mutex::new(HashMap::new()),
        }
    })
}

pub fn service(engine: &Shared) -> Arc<Service> {
    state(engine).service.clone()
}

#[cfg(test)]
pub async fn shutdown(engine: &Shared) {
    if let Some(discovery) = engine.existing_ext::<Discovery>() {
        discovery.disk.flush(Duration::from_secs(2)).await;
    }
}

fn reply(result: Result<Value, Failure>) -> Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err(error) => {
            let status = http::StatusCode::from_u16(error.status)
                .unwrap_or(http::StatusCode::INTERNAL_SERVER_ERROR);
            (status, Json(json!({ "error": error.message }))).into_response()
        }
    }
}

fn media_of(query: &Query) -> String {
    query
        .get("media")
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "all".into())
}

fn page_of(query: &Query) -> f64 {
    match query.get("page") {
        Some(page) if !page.is_empty() => jsv::number_from_str(&page),
        _ => 1.0,
    }
}

async fn rows(
    State(engine): State<Shared>,
    Path(row): Path<String>,
    RawQuery(raw): RawQuery,
) -> Response {
    let query = Query::parse(raw.as_deref());
    let service = service(&engine);
    if query.get("refresh").as_deref() == Some("1") {
        service.clear();
    }
    reply(service.row(&row, &media_of(&query), page_of(&query)).await)
}

async fn opening(State(engine): State<Shared>, RawQuery(raw): RawQuery) -> Response {
    let query = Query::parse(raw.as_deref());
    let service = service(&engine);
    reply(if query.get("saved").as_deref() == Some("1") {
        service
            .saved_opening_page(&media_of(&query), page_of(&query))
            .await
    } else if query.get("page").is_some() {
        service
            .opening_page(&media_of(&query), page_of(&query))
            .await
    } else {
        service.opening(&media_of(&query)).await
    })
}

async fn feed(State(engine): State<Shared>, RawQuery(raw): RawQuery) -> Response {
    let query = Query::parse(raw.as_deref());
    let service = service(&engine);
    let page = page_of(&query);
    if query.get("refresh").as_deref() == Some("1") && page == 1.0 {
        service.clear();
    }
    reply(service.feed(&media_of(&query), page, &query.object()).await)
}

async fn for_you(State(engine): State<Shared>, RawQuery(raw): RawQuery) -> Response {
    let query = Query::parse(raw.as_deref());
    let service = service(&engine);
    if query.get("refresh").as_deref() == Some("1") {
        service.clear();
    }
    reply(service.for_you(&media_of(&query)).await)
}

async fn title(
    State(engine): State<Shared>,
    Path((kind, id)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
) -> Response {
    let query = Query::parse(raw.as_deref());
    reply(
        service(&engine)
            .details_refresh(
                &kind,
                jsv::number_from_str(&id),
                query.get("refresh").as_deref() == Some("1"),
            )
            .await,
    )
}

async fn poster(
    State(engine): State<Shared>,
    Path((kind, id)): Path<(String, String)>,
) -> Response {
    reply(
        service(&engine)
            .poster(&kind, jsv::number_from_str(&id))
            .await,
    )
}

async fn person(
    State(engine): State<Shared>,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
) -> Response {
    let query = Query::parse(raw.as_deref());
    reply(
        service(&engine)
            .person_refresh(
                jsv::number_from_str(&id),
                query.get("refresh").as_deref() == Some("1"),
            )
            .await,
    )
}

async fn likes(State(engine): State<Shared>) -> Response {
    let service = service(&engine);
    reply(
        tokio::task::spawn_blocking(move || service.likes())
            .await
            .unwrap_or_else(|_| Err(Failure::new(500, "Your likes could not be read."))),
    )
}

async fn series(
    State(engine): State<Shared>,
    Path((kind, id)): Path<(String, String)>,
) -> Response {
    reply(
        service(&engine)
            .series(&kind, jsv::number_from_str(&id))
            .await,
    )
}

async fn like_badges(State(engine): State<Shared>, body: Bytes) -> Response {
    let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
    reply(service(&engine).like_badges(&body).await)
}

async fn like_updates(State(engine): State<Shared>) -> Response {
    let service = service(&engine);
    reply(
        tokio::task::spawn_blocking(move || service.like_updates())
            .await
            .unwrap_or_else(|_| Err(Failure::new(500, "Likes updates could not be read."))),
    )
}

async fn check_like_updates(State(engine): State<Shared>) -> Response {
    reply(service(&engine).check_like_updates().await)
}

async fn mark_like_updates(State(engine): State<Shared>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let service = service(&engine);
    reply(
        tokio::task::spawn_blocking(move || service.mark_like_updates(&body))
            .await
            .unwrap_or_else(|_| Err(Failure::new(500, "Likes updates could not be saved."))),
    )
}

async fn like(
    State(engine): State<Shared>,
    Path((kind, id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);

    let value = body
        .get("title")
        .filter(|v| truthy(Some(v)))
        .cloned()
        .unwrap_or_else(|| json!({}));
    reply(
        service(&engine)
            .like_blocking(kind, jsv::number_from_str(&id), Some(value))
            .await,
    )
}

async fn unlike(
    State(engine): State<Shared>,
    Path((kind, id)): Path<(String, String)>,
) -> Response {
    reply(
        service(&engine)
            .like_blocking(kind, jsv::number_from_str(&id), None)
            .await,
    )
}

const IMAGE_SIZES: &[&str] = &["w92", "w154", "w185", "w342", "w500", "w780", "w1280"];
pub(super) const IMAGE_MAX_BYTES: usize = 8 * 1024 * 1024;
const IMAGE_CACHE_BYTES: usize = 64 * 1024 * 1024;
pub(super) const DETAIL_ARTWORK_SLOTS: usize = 20;

pub(super) fn accept_image(
    requested: &url::Url,
    answered: &url::Url,
    status: http::StatusCode,
    content_type: &str,
) -> Result<String, ()> {
    if !status.is_success() || answered != requested {
        return Err(());
    }
    let mime = content_type.split(';').next().unwrap_or("");
    if !["image/jpeg", "image/png", "image/webp"].contains(&mime) {
        return Err(());
    }
    Ok(mime.to_string())
}

pub(super) async fn fetch_image(engine: &Shared, url: &str) -> Result<(Bytes, String), ()> {
    let parsed = url::Url::parse(url).map_err(|_| ())?;

    let client = engine
        .net
        .client_no_redirects(&parsed, None)
        .await
        .map_err(|_| ())?;
    let mut response = client
        .get(parsed.clone())
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .map_err(|_| ())?;
    let content_type = response
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let mime = accept_image(&parsed, response.url(), response.status(), content_type)?;

    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
        body.extend_from_slice(&chunk);
        if body.len() > IMAGE_MAX_BYTES {
            return Err(());
        }
    }
    Ok((Bytes::from(body), mime))
}

pub(super) async fn image(State(engine): State<Shared>, RawQuery(raw): RawQuery) -> Response {
    let query = Query::parse(raw.as_deref());
    let path = artwork(query.single("path").map(Value::String).as_ref());
    let size = query
        .get("size")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "w342".into());
    let detail = query.get("priority").as_deref() == Some("detail");
    let Value::String(path) = path else {
        return reply(Err(Failure::new(400, "Invalid image.")));
    };
    if !IMAGE_SIZES.contains(&size.as_str()) {
        return reply(Err(Failure::new(400, "Invalid image.")));
    }
    let key = format!("{size}{path}");
    let discovery = state(&engine);
    let hit = discovery.images.lock().get(&key);

    let cached_only = query.get("cached").as_deref() == Some("1")
        && !discovery.image_pending.lock().contains_key(&key);
    let item = match hit {
        Some(item) => Ok(item),
        None if cached_only => match match discovery.disk.image(key.clone()).await {
            Some(value) => Some(value),
            None => larger_copy(&discovery, &size, &path).await,
        } {
            Some(value) => {
                let mut cache = discovery.images.lock();
                if !cache.items.contains_key(&key) {
                    cache.insert(key.clone(), value.clone());
                }
                Ok(value)
            }
            None => return reply(Err(Failure::new(404, "Artwork is not saved yet."))),
        },
        None => {
            let shared = {
                let mut pending = discovery.image_pending.lock();
                match pending.get(&key) {
                    Some(existing) => existing.clone(),
                    None => {
                        let (engine, owner, task_key) =
                            (engine.clone(), discovery.clone(), key.clone());
                        let url = format!("https://image.tmdb.org/t/p/{size}{path}");
                        let handle = tokio::spawn(async move {
                            let result = async {
                                let saved = match owner.disk.image(task_key.clone()).await {
                                    Some(value) => Some(value),
                                    None => larger_copy(&owner, &size, &path).await,
                                };
                                let value = match saved {
                                    Some(value) => value,
                                    None => {
                                        let queue = if size == "w1280" {
                                            &owner.backdrop_queue
                                        } else if detail {
                                            &owner.detail_artwork_queue
                                        } else {
                                            &owner.artwork_queue
                                        };
                                        let slot =
                                            queue.clone().acquire_owned().await.map_err(|_| ())?;
                                        let value = fetch_image(&engine, &url).await?;
                                        drop(slot);

                                        owner.disk.save_image_later(
                                            task_key.clone(),
                                            value.0.clone(),
                                            value.1.clone(),
                                        );
                                        value
                                    }
                                };
                                owner.images.lock().insert(task_key.clone(), value.clone());
                                Ok(value)
                            }
                            .await;
                            owner.image_pending.lock().remove(&task_key);
                            result
                        });
                        let future: BoxFuture<'static, Result<(Bytes, String), ()>> =
                            async move { handle.await.unwrap_or(Err(())) }.boxed();
                        let shared = future.shared();
                        pending.insert(key.clone(), shared.clone());
                        shared
                    }
                }
            };
            shared.await
        }
    };
    match item {
        Ok((bytes, mime)) => ([(http::header::CONTENT_TYPE, mime)], bytes).into_response(),
        Err(()) => reply(Err(Failure::new(
            502,
            "Artwork is temporarily unavailable.",
        ))),
    }
}

async fn larger_copy(owner: &Arc<Discovery>, size: &str, path: &str) -> Option<(Bytes, String)> {
    let start = IMAGE_SIZES.iter().position(|known| *known == size)? + 1;
    for larger in &IMAGE_SIZES[start..] {
        let key = format!("{larger}{path}");
        let hit = owner.images.lock().items.get(&key).cloned();
        if let Some(hit) = hit {
            return Some(hit);
        }
        if let Some(hit) = owner.disk.image(key).await {
            return Some(hit);
        }
    }
    None
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/discovery/rows/{row}", get(rows))
        .route("/api/discovery/opening", get(opening))
        .route("/api/discovery/feed", get(feed))
        .route("/api/discovery/for-you", get(for_you))
        .route("/api/discovery/title/{kind}/{id}", get(title))
        .route("/api/discovery/series/{kind}/{id}", get(series))
        .route("/api/discovery/poster/{kind}/{id}", get(poster))
        .route("/api/discovery/person/{id}", get(person))
        .route("/api/discovery/likes", get(likes))
        .route(
            "/api/discovery/likes/badges",
            axum::routing::post(like_badges),
        )
        .route("/api/discovery/likes/updates", get(like_updates))
        .route(
            "/api/discovery/likes/updates/check",
            axum::routing::post(check_like_updates),
        )
        .route(
            "/api/discovery/likes/updates/mark",
            axum::routing::post(mark_like_updates),
        )
        .route(
            "/api/discovery/likes/{kind}/{id}",
            axum::routing::put(like).delete(unlike),
        )
        .route("/api/discovery/image", get(image))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::fixture;

    #[tokio::test]
    async fn legacy_likes_preserve_valid_choices_and_never_break_the_feed() {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = server.local_addr().unwrap();
        let router=axum::Router::new().fallback(|| async {
            axum::Json(json!({"page":1,"total_pages":1,"results":[{"id":17,"media_type":"movie","title":"Example","release_date":"2003-01-01","poster_path":"/sample.jpg","backdrop_path":"/sample.jpg","vote_average":7.2}]}))
        });
        let server = tokio::spawn(async move { axum::serve(server, router).await.unwrap() });
        for (contents, expected) in [
            (None, 1),
            (Some("{"), 1),
            (
                Some(r#"{"version":1,"likes":[{"mediaType":"movie","id":17}]}"#),
                0,
            ),
        ] {
            let engine = fixture::engine().await;
            let path = engine.paths.data.join("discovery.json");
            if let Some(raw) = contents {
                std::fs::write(&path, raw).unwrap();
            }
            engine
                .config
                .set("TMDB_READ_TOKEN", "local-legacy-likes-test");
            engine
                .config
                .set("TBOT_TEST_TMDB_URL", &format!("http://{address}"));
            engine.start();
            let (status, reply) =
                fixture::call(&engine, "/api/discovery/feed?media=movie&page=1", None).await;
            assert_eq!(status, 200, "{reply}");
            assert_eq!(
                reply["items"].as_array().unwrap().len(),
                expected,
                "{reply}"
            );
            assert_eq!(std::fs::read_to_string(&path).ok().as_deref(), contents);
            let weak = Arc::downgrade(&engine);
            fixture::close(engine).await;
            assert!(weak.upgrade().is_none(), "discovery retained the engine");
        }
        server.abort();
    }
}
