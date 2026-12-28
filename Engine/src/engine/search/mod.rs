pub mod crawl_utils;
pub mod http;
pub mod library;
pub mod live;
pub mod request_log;
pub mod routes;
pub mod scheduler;
pub mod sources;
pub mod task;
pub mod titles;
pub mod tmdb;
pub mod util;

use super::Shared;
use axum::Router;
use serde_json::Value;
use std::sync::Arc;

pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

pub type ReportFn = Arc<dyn Fn(Value) + Send + Sync>;

pub fn noop_log() -> Log {
    Arc::new(|_| {})
}

pub fn routes() -> Router<Shared> {
    sources::filmparser::register();
    Router::new().merge(routes::routes()).merge(live::routes())
}
