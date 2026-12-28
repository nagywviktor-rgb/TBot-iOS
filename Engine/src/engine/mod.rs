pub(crate) use tokio::task as runtime;

pub mod activity;
pub mod activity_net;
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
pub mod native_shared;
pub mod net;
pub mod release_check;
pub mod results;
pub mod schema;
pub mod search;
pub mod settings;
pub mod shared;
pub mod source_averages;
pub mod subtitles;
pub mod suggestions;
pub mod tmdb;
pub(crate) mod versions;

use crate::paths::Paths;
use axum::body::Body;
use axum::Router;
use bytes::Bytes;
use http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

pub struct Engine {
    pub paths: Paths,
    pub db: Arc<db::Db>,
    pub config: config::Config,
    pub net: net::Net,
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
            paths,
            db,
            config,
            net,
            ext: Default::default(),
        })
    }

    pub fn start(self: &Shared) {
        self.net.start(self.db.clone());

        subtitles::start(self);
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

    pub async fn shutdown(self: &Shared) {
        subtitles::shutdown(self).await;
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
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl ApiResponse {
    pub fn content_type(&self) -> String {
        self.headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
    }
}

pub fn router(engine: Shared) -> Router {
    Router::new()
        .merge(credentials::routes())
        .merge(search::routes())
        .merge(settings::routes())
        .merge(subtitles::routes())
        .merge(activity::routes())
        .merge(tmdb::routes())
        .merge(discovery::routes())
        .merge(release_check::routes())
        .merge(suggestions::routes())
        .merge(results::routes())
        .merge(cloud::routes())
        .merge(guangya::routes())
        .merge(versions::routes())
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
            let response = self
                .router
                .clone()
                .oneshot(request)
                .await
                .map_err(|e| e.to_string())?;
            let (parts, body) = response.into_parts();
            let bytes = body.collect().await.map_err(|e| e.to_string())?.to_bytes();
            Ok::<_, String>(ApiResponse {
                status: parts.status.as_u16(),
                headers: parts.headers,
                body: bytes,
            })
        };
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
