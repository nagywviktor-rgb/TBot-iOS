use super::{Failure, RequestFn, Service};
use crate::engine::jsv;
use crate::engine::tmdb::{self, FetchError, Query};
use crate::engine::{credentials, Shared};
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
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

fn tmdb_request(engine: Shared, queue: Arc<Semaphore>, background: Arc<Semaphore>) -> RequestFn {
    // The service lives inside the engine. Do not retain the engine via
    // its metadata request closure, even when a cache watcher is active.
    let engine = Arc::downgrade(&engine);
    Arc::new(move |endpoint: String, query: Map<String, Value>| {
        let engine = engine.clone();
        let queue = queue.clone();
        let background = background.clone();
        async move {
            let _background = if super::disk::metadata_key(&endpoint, &query) {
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
                FetchError::Status(404) => {
                    Failure::new(404, "This title is no longer available on TMDB.")
                }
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
        let disk = super::disk::DiskCache::new(engine.paths.data.join("discovery-cache.sqlite"));
        let service = Service::new(
            tmdb_request(engine.clone(), metadata_queue, background_queue),
            engine.paths.data.join("discovery.json"),
            disk.clone(),
        );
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

async fn feed(State(engine): State<Shared>, RawQuery(raw): RawQuery) -> Response {
    let query = Query::parse(raw.as_deref());
    let service = service(&engine);
    let page = page_of(&query);
    if query.get("refresh").as_deref() == Some("1") && page == 1.0 {
        service.clear();
    }
    reply(service.feed(&media_of(&query), page, &query.object()).await)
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

pub(super) const IMAGE_MAX_BYTES: usize = 8 * 1024 * 1024;
const IMAGE_CACHE_BYTES: usize = 64 * 1024 * 1024;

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
        .client_no_redirects(&parsed)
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

// Cloud is the only iPhone caller of the disk-backed TMDB image cache.
pub(crate) async fn cloud_poster_bytes(engine: &Shared, path: &str) -> Result<(Bytes, String), ()> {
    if !super::ARTWORK.is_match(path) {
        return Err(());
    }
    let key = format!("w342{path}");
    let owner = state(engine);
    if let Some(hit) = owner.images.lock().get(&key) {
        return Ok(hit);
    }
    let pending = {
        let mut tasks = owner.image_pending.lock();
        tasks
            .entry(key.clone())
            .or_insert_with(|| {
                let (engine, owner, path) = (engine.clone(), owner.clone(), path.to_owned());
                let handle = tokio::spawn(async move {
                    let result = load_poster(&engine, &owner, &key, &path).await;
                    if let Ok(value) = &result {
                        owner.images.lock().insert(key.clone(), value.clone());
                    }
                    owner.image_pending.lock().remove(&key);
                    result
                });
                async move { handle.await.unwrap_or(Err(())) }
                    .boxed()
                    .shared()
            })
            .clone()
    };
    pending.await
}

async fn load_poster(
    engine: &Shared,
    owner: &Discovery,
    key: &str,
    path: &str,
) -> Result<(Bytes, String), ()> {
    if let Some(hit) = owner.disk.image(key.to_owned()).await {
        return Ok(hit);
    }
    for larger in ["w500", "w780", "w1280"] {
        let key = format!("{larger}{path}");
        let hit = owner.images.lock().items.get(&key).cloned();
        if let Some(hit) = hit {
            return Ok(hit);
        }
        if let Some(hit) = owner.disk.image(key).await {
            return Ok(hit);
        }
    }
    let _slot = owner.artwork_queue.acquire().await.map_err(|_| ())?;
    let value = fetch_image(engine, &format!("https://image.tmdb.org/t/p/{key}")).await?;
    owner
        .disk
        .save_image_later(key.to_owned(), value.0.clone(), value.1.clone());
    Ok(value)
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/discovery/feed", get(feed))
        .route("/api/discovery/title/{kind}/{id}", get(title))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::fixture;

    #[tokio::test]
    async fn cloud_uses_cached_larger_artwork_without_exposing_the_desktop_route() {
        let engine = fixture::engine().await;
        let owner = state(&engine);
        let bytes = Bytes::from_static(b"test poster");
        owner
            .disk
            .save_image_later("w500/sample.jpg".into(), bytes.clone(), "image/jpeg".into());
        owner.disk.flush(Duration::from_secs(3)).await;
        let (poster, mime) = cloud_poster_bytes(&engine, "/sample.jpg").await.unwrap();
        assert_eq!((poster, mime.as_str()), (bytes, "image/jpeg"));
        assert!(cloud_poster_bytes(&engine, "/../bad.jpg").await.is_err());
        assert!(owner.image_pending.lock().is_empty());
        drop(owner);
        for path in [
            "/api/discovery/image",
            "/api/discovery/likes",
            "/api/discovery/opening",
        ] {
            assert_eq!(fixture::call(&engine, path, None).await.0, 404);
        }
        fixture::close(engine).await;
    }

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
            if expected > 0 {
                assert_eq!(reply["items"][0]["trending"], true);
                let (_, personal) = fixture::call(
                    &engine,
                    "/api/discovery/feed?media=all&page=1&person=33",
                    None,
                )
                .await;
                assert_eq!(personal["items"][0]["personID"], 33);
                let (_, generic) =
                    fixture::call(&engine, "/api/discovery/feed?media=all&page=1", None).await;
                assert!(generic["items"][0].get("personID").is_none());
            }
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
