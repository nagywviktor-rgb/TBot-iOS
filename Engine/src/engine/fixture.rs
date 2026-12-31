//! Disposable offline engine for DB, HTTP loopback and account tests.
use super::{Dispatcher, Engine, Shared};
use crate::paths::Paths;
use serde_json::Value;
use std::time::Duration;

pub(crate) async fn engine() -> Shared {
    let root = std::env::temp_dir().join(format!("tbot-fixture-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&root).unwrap();
    let paths = Paths::new(root);
    paths.ensure();
    std::fs::create_dir(&paths.engine).unwrap();
    let engine = Engine::new(paths);
    engine.db.open_in_background();
    engine.db.ready().await.unwrap();
    engine
}

pub(crate) async fn call(engine: &Shared, path: &str, body: Option<Value>) -> (u16, Value) {
    let method = if body.is_some() {
        http::Method::POST
    } else {
        http::Method::GET
    };
    let response = Dispatcher::new(engine.clone())
        .dispatch(
            method,
            path,
            body.map(|v| v.to_string().into_bytes()),
            "application/json",
            Duration::from_secs(10),
        )
        .await
        .unwrap();
    (
        response.status,
        serde_json::from_slice(&response.body).unwrap(),
    )
}

pub(crate) async fn close(engine: Shared) {
    engine.shutdown().await;
    let root = engine.paths.root.clone();
    drop(engine);
    assert_eq!(root.parent(), Some(std::env::temp_dir().as_path()));
    assert!(root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("tbot-fixture-"));
    std::fs::remove_dir_all(root).unwrap();
}
