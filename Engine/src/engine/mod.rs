pub(crate) use tokio::task as runtime;

pub mod breaker;
pub mod browser {
    pub mod mini4k;
}
pub mod cloud;
pub(crate) mod cloud_posters;
pub mod config;
pub mod credentials;
pub mod db;
pub mod discovery;
pub mod guangya;

pub mod jsv;
pub use tbot_native_shared as native_shared;
pub mod net;
pub mod release_check;
pub mod schema;
pub mod search;
pub mod shared;
pub mod subtitles;
pub mod suggestions;
pub mod tmdb;

use crate::paths::Paths;
use axum::body::Body;
use axum::Router;
use bytes::Bytes;
use http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

pub struct Engine {
    pub paths: Paths,
    pub db: Arc<db::Db>,
    pub config: config::Config,
    pub net: net::Net,
    pub diagnostics: search::request_log::Diagnostics,
    ext: parking_lot::Mutex<
        std::collections::HashMap<std::any::TypeId, Arc<dyn std::any::Any + Send + Sync>>,
    >,
}

pub type Shared = Arc<Engine>;

impl Engine {
    pub fn new(paths: Paths) -> Shared {
        Self::with_network(paths, net::Net::new())
    }

    pub fn with_network(paths: Paths, net: net::Net) -> Shared {
        let db = db::Db::new(paths.engine.join("torrents.db"));
        let config = config::Config::load(&paths.engine);
        net.set_alist_bind_ip(config.raw("ALIST_BIND_IP"));
        Arc::new(Engine {
            diagnostics: search::request_log::Diagnostics::new(paths.engine.clone()),
            paths,
            db,
            config,
            net,
            ext: Default::default(),
        })
    }

    pub fn start(self: &Shared) {
        self.net.start(self.db.clone());
        // Mobile never starts the unattended 115 organizer. Existing jobs remain on disk.
    }

    pub fn ext<T: Send + Sync + 'static>(&self, init: impl FnOnce() -> T) -> Arc<T> {
        let mut map = self.ext.lock();
        let entry = map
            .entry(std::any::TypeId::of::<T>())
            .or_insert_with(|| Arc::new(init()));
        entry.clone().downcast::<T>().expect("feature state type")
    }

    pub fn existing_ext<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.ext
            .lock()
            .get(&std::any::TypeId::of::<T>())
            .and_then(|entry| entry.clone().downcast::<T>().ok())
    }

    // The phone owns a single process-lifetime engine. Fixtures must drain
    // pending work before closing SQLite and releasing their temporary data.
    #[cfg(test)]
    pub async fn shutdown(self: &Shared) {
        discovery::shutdown(self).await;
        self.net.close();
        search::library::write::close(self).await;
        if let Err(message) = self.db.close_async().await {
            crate::log::log(format!("[Database Close] {message}"));
        }
    }
}

pub struct ApiResponse {
    pub status: u16,
    pub retry_after: Option<String>,
    pub body: Bytes,
}

pub fn router(engine: Shared) -> Router {
    Router::new()
        .merge(credentials::routes())
        .merge(search::routes())
        .merge(discovery::routes())
        .merge(release_check::routes())
        .merge(suggestions::routes())
        .merge(cloud::routes())
        .merge(guangya::routes())
        .fallback(unknown_route)
        .with_state(engine)
}

pub async fn unknown_route() -> axum::response::Response {
    json_error(StatusCode::NOT_FOUND, "Not found")
}

pub struct Dispatcher {
    router: Router,
}

impl Dispatcher {
    pub fn new(engine: Shared) -> Self {
        Dispatcher {
            router: router(engine),
        }
    }

    pub async fn dispatch(
        &self,
        method: Method,
        path_and_query: &str,
        body: Option<Vec<u8>>,
        accept: &str,
        timeout: Duration,
    ) -> Result<ApiResponse, String> {
        let mut request = Request::builder()
            .method(method)
            .uri(path_and_query)
            .header(http::header::ACCEPT, accept);
        if body.is_some() {
            request = request.header(http::header::CONTENT_TYPE, "application/json");
        }
        let request = request
            .body(body.map(Body::from).unwrap_or_else(Body::empty))
            .map_err(|e| e.to_string())?;
        let work = async {
            let Ok(response) = self.router.clone().oneshot(request).await;
            let (parts, body) = response.into_parts();
            let bytes = body.collect().await.map_err(|e| e.to_string())?.to_bytes();
            Ok::<_, String>(ApiResponse {
                status: parts.status.as_u16(),
                retry_after: parts
                    .headers
                    .get(http::header::RETRY_AFTER)
                    .and_then(|h| h.to_str().ok())
                    .map(|v| v.chars().take(128).collect()),
                body: bytes,
            })
        };
        if matches!(
            path_and_query.split('?').next(),
            Some("/api/live-search" | "/api/torrents/live")
        ) {
            use search::task::{with_signal, CrawlError, Signal};
            let lifetime = Signal::new();
            tokio::select! {
                biased;
                _=lifetime.wait_budget(timeout)=>{
                    lifetime.abort(CrawlError::new("Live search timed out.").code("TBOT_CRAWL_DEADLINE"));
                    return Err("The request timed out.".into());
                }
                result=with_signal(lifetime.clone(),work)=>return result,
            }
        }
        match tokio::time::timeout(timeout, work).await {
            Ok(result) => result,
            Err(_) => Err("The request timed out.".into()),
        }
    }
}

pub fn json_error(status: StatusCode, message: &str) -> axum::response::Response {
    use axum::response::IntoResponse;
    (status, axum::Json(serde_json::json!({ "error": message }))).into_response()
}

#[cfg(test)]
pub(crate) mod fixture;
