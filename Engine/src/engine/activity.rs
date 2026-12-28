use super::activity_net::{self, Exchanger, Resolver, Tracker, ABORTED};
use super::settings::body_json;
use super::{json_error, Shared};
use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::future::BoxFuture;
use http::StatusCode;
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

const RUN_KEEP: Duration = Duration::from_secs(300);
const CACHE_FOR: Duration = Duration::from_secs(600);

struct Lane {
    permits: Semaphore,
    waiting: AtomicUsize,
}

struct WaitingGuard<'a>(&'a AtomicUsize);
impl Drop for WaitingGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Lane {
    fn new(limit: usize) -> Self {
        Lane {
            permits: Semaphore::new(limit),
            waiting: AtomicUsize::new(0),
        }
    }

    async fn run<T>(
        &self,
        token: &CancellationToken,
        work: impl std::future::Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        if self.waiting.fetch_add(1, Ordering::SeqCst) >= 100 {
            self.waiting.fetch_sub(1, Ordering::SeqCst);
            return Err("Activity queue full".into());
        }
        let waiting = WaitingGuard(&self.waiting);

        let permit = tokio::select! {
            permit = self.permits.acquire() => permit,
            _ = token.cancelled() => { return Err("Cancelled".into()); }
        };
        drop(waiting);
        let _permit = permit.map_err(|_| "Cancelled".to_string())?;
        if token.is_cancelled() {
            return Err("Cancelled".into());
        }
        work.await
    }
}

struct Run {
    token: CancellationToken,
    active: usize,
    until: Instant,
}

impl Run {
    fn new() -> Self {
        Run {
            token: CancellationToken::new(),
            active: 0,
            until: Instant::now() + RUN_KEEP,
        }
    }
}

pub type ScrapeFn = Arc<
    dyn Fn(
            Tracker,
            Vec<String>,
            CancellationToken,
            u64,
        ) -> BoxFuture<'static, Result<Vec<Value>, String>>
        + Send
        + Sync,
>;
pub type DiscoverFn = Arc<
    dyn Fn(String, CancellationToken, u64) -> BoxFuture<'static, Result<Option<Value>, String>>
        + Send
        + Sync,
>;
pub type EnabledFn = Arc<dyn Fn() -> bool + Send + Sync>;

pub struct Service {
    scrape: ScrapeFn,
    discover: DiscoverFn,
    trackers: Vec<Tracker>,
    is_enabled: EnabledFn,
    tracker_lane: Lane,
    discovery_lane: Lane,
    cache: Mutex<IndexMap<String, (Value, Instant)>>,
    runs: Mutex<HashMap<String, Run>>,
}

fn valid_run_id(id: &str) -> bool {
    (8..=80).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn run_id(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) if n.as_f64() != Some(0.0) => n.to_string(),
        _ => String::new(),
    }
}

fn usable_total(item: &Value) -> Option<u64> {
    let total = item.get("total")?;
    if let Some(n) = total.as_u64() {
        return (n <= 9_007_199_254_740_991).then_some(n);
    }
    total
        .as_f64()
        .filter(|f| f.fract() == 0.0 && *f >= 0.0 && *f <= 9_007_199_254_740_991.0)
        .map(|f| f as u64)
}

struct ActiveGuard<'a> {
    service: &'a Service,
    id: String,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        {
            let mut runs = self.service.runs.lock();
            if let Some(run) = runs.get_mut(&self.id) {
                run.active = run.active.saturating_sub(1);
                run.until = Instant::now() + RUN_KEEP;
            }
        }
        self.service.trim();
    }
}

impl Service {
    pub fn new(
        scrape: ScrapeFn,
        discover: DiscoverFn,
        trackers: Vec<Tracker>,
        is_enabled: EnabledFn,
    ) -> Self {
        Service {
            scrape,
            discover,
            trackers,
            is_enabled,
            tracker_lane: Lane::new(2),
            discovery_lane: Lane::new(1),
            cache: Mutex::new(IndexMap::new()),
            runs: Mutex::new(HashMap::new()),
        }
    }

    fn trim(&self) {
        let now = Instant::now();
        {
            let mut cache = self.cache.lock();
            cache.retain(|_, (_, expires)| *expires > now);
            while cache.len() > 4000 {
                cache.shift_remove_index(0);
            }
        }
        self.runs
            .lock()
            .retain(|_, run| run.active > 0 || run.until >= now);
    }

    pub fn cancel(&self, id: &str) {
        if !valid_run_id(id) {
            return;
        }
        self.trim();
        let mut runs = self.runs.lock();
        if !runs.contains_key(id) && runs.len() < 100 {
            runs.insert(id.to_string(), Run::new());
        }
        if let Some(run) = runs.get_mut(id) {
            run.token.cancel();
            run.until = Instant::now() + RUN_KEEP;
        }
    }

    pub fn stop(&self) {
        let ids: Vec<String> = self.runs.lock().keys().cloned().collect();
        for id in ids {
            self.cancel(&id);
        }
        self.cache.lock().clear();
    }

    fn usable(&self, token: &CancellationToken) -> Result<(), String> {
        if token.is_cancelled() {
            return Err(ABORTED.into());
        }
        if !(self.is_enabled)() {
            self.stop();
            return Err("Activity disabled".into());
        }
        Ok(())
    }

    fn save(&self, results: &Mutex<IndexMap<String, Value>>, observation: Value) {
        let hash = observation
            .get("hash")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        self.cache.lock().insert(
            hash.clone(),
            (observation.clone(), Instant::now() + CACHE_FOR),
        );
        results.lock().insert(hash, observation);
    }

    pub async fn check(&self, body: &Value) -> Result<Value, String> {
        if !(self.is_enabled)() {
            return Ok(json!({ "disabled": true, "results": [] }));
        }
        let id = run_id(body.get("runId"));
        let mode = body.get("mode").and_then(Value::as_str).unwrap_or("");
        let fallback = mode == "fallback";
        let hashes: Option<Vec<String>> =
            body.get("hashes")
                .and_then(Value::as_array)
                .and_then(|list| {
                    list.iter()
                        .map(|h| {
                            h.as_str()
                                .filter(|h| super::activity_net::hex40(h))
                                .map(str::to_string)
                        })
                        .collect()
                });
        let hashes = match hashes {
            Some(hashes)
                if valid_run_id(&id)
                    && (mode == "tracker" || fallback)
                    && hashes.len() <= if fallback { 1 } else { 100 } =>
            {
                hashes
            }
            _ => return Err("Invalid activity request".into()),
        };
        self.trim();
        let token = {
            let mut runs = self.runs.lock();
            if !runs.contains_key(&id) {
                if runs.len() >= 100 {
                    return Err("Activity queue full".into());
                }
                runs.insert(id.clone(), Run::new());
            }
            let run = runs.get_mut(&id).expect("run");
            run.active += 1;
            run.token.clone()
        };
        let _guard = ActiveGuard { service: self, id };

        let watch = async {
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if !(self.is_enabled)() {
                    self.stop();
                }
            }
        };
        tokio::select! {
            result = self.work(&token, hashes, fallback) => result,
            _ = watch => unreachable!(),
        }
    }

    async fn work(
        &self,
        token: &CancellationToken,
        hashes: Vec<String>,
        fallback: bool,
    ) -> Result<Value, String> {
        let results: Mutex<IndexMap<String, Value>> = Mutex::new(IndexMap::new());
        let mut missing: Vec<String> = Vec::new();
        self.usable(token)?;
        {
            let cache = self.cache.lock();
            let now = Instant::now();
            let mut seen = std::collections::HashSet::new();
            for hash in hashes {
                if !seen.insert(hash.clone()) {
                    continue;
                }
                match cache.get(&hash) {
                    Some((value, expires)) if *expires > now => {
                        results.lock().insert(hash, value.clone());
                    }
                    _ => missing.push(hash),
                }
            }
        }
        let timeout_ms = if fallback { 6000 } else { 4000 };
        let mut work = Vec::new();
        for batch in missing.chunks(50) {
            for tracker in &self.trackers {
                let batch = batch.to_vec();
                let results = &results;
                work.push(self.tracker_lane.run(token, async move {
                    self.usable(token)?;
                    match (self.scrape)(tracker.clone(), batch.clone(), token.clone(), timeout_ms)
                        .await
                    {
                        Ok(observations) => {
                            self.usable(token)?;
                            let mut results = results.lock();
                            for item in observations {
                                let Some(hash) =
                                    item.get("hash").and_then(Value::as_str).map(str::to_string)
                                else {
                                    continue;
                                };
                                let Some(total) = usable_total(&item) else {
                                    continue;
                                };
                                if !batch.contains(&hash) {
                                    continue;
                                }

                                let better = results.get(&hash).is_none_or(|prior| {
                                    usable_total(prior).is_none_or(|p| total > p)
                                });
                                if better {
                                    results.insert(hash, item);
                                }
                            }
                        }
                        Err(error) if token.is_cancelled() => return Err(error),
                        Err(_) => {}
                    }
                    Ok(())
                }));
            }
        }
        futures::future::try_join_all(work).await?;
        self.usable(token)?;
        let tracker_hits: Vec<Value> = results
            .lock()
            .values()
            .filter(|v| {
                v.get("method") == Some(&json!("tracker"))
                    && v.get("hash")
                        .and_then(Value::as_str)
                        .is_some_and(|h| missing.iter().any(|m| m == h))
            })
            .cloned()
            .collect();
        for value in tracker_hits {
            self.save(&results, value);
        }
        if fallback {
            for hash in &missing {
                if results.lock().contains_key(hash) {
                    continue;
                }
                let observation = self
                    .discovery_lane
                    .run(token, async {
                        self.usable(token)?;
                        (self.discover)(hash.clone(), token.clone(), 10_000).await
                    })
                    .await?;
                self.usable(token)?;
                if let Some(observation) = observation {
                    self.save(&results, observation);
                }
            }
        }
        let list: Vec<Value> = results.into_inner().into_values().collect();
        Ok(json!({ "results": list }))
    }
}

fn flag_path(engine: &Shared) -> PathBuf {
    engine
        .paths
        .source()
        .join("desktop")
        .join("activity-feature.json")
}

pub fn flag_enabled(path: &std::path::Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(t.trim_start_matches('\u{feff}')).ok())
        .is_some_and(|v| v.get("enabled") == Some(&Value::Bool(true)))
}

struct Installed(Service);

fn service(engine: &Shared) -> Arc<Installed> {
    let weak = Arc::downgrade(engine);
    let flag = flag_path(engine);
    engine.ext(move || {
        let (resolve, exchange): (Resolver, Exchanger) = activity_net::live(weak);
        let (r1, e1) = (resolve.clone(), exchange.clone());
        let scrape: ScrapeFn = Arc::new(move |tracker, hashes, token, ms| {
            let (r, e) = (r1.clone(), e1.clone());
            Box::pin(
                async move { activity_net::scrape(&tracker, &hashes, token, ms, &r, &e).await },
            )
        });
        let discover: DiscoverFn = Arc::new(move |hash, token, ms| {
            let (r, e) = (resolve.clone(), exchange.clone());
            Box::pin(async move {
                let options = activity_net::DiscoverOptions {
                    timeout_ms: ms,
                    max_queries: 48,
                    bootstrap: activity_net::bootstrap(),
                };
                activity_net::discover(&hash, token, options, &r, &e).await
            })
        });
        let is_enabled: EnabledFn = Arc::new(move || flag_enabled(&flag));
        Installed(Service::new(
            scrape,
            discover,
            activity_net::trackers(),
            is_enabled,
        ))
    })
}

async fn check(State(engine): State<Shared>, body: Bytes) -> Response {
    let body = body_json(&body);
    let installed = service(&engine);

    match installed.0.check(&body).await {
        Ok(value) => Json(value).into_response(),
        Err(message) => json_error(StatusCode::BAD_REQUEST, &message),
    }
}

async fn cancel(State(engine): State<Shared>, body: Bytes) -> Response {
    let body = body_json(&body);
    service(&engine).0.cancel(&run_id(body.get("runId")));
    Json(json!({ "cancelled": true })).into_response()
}

async fn status(State(engine): State<Shared>) -> Response {
    Json(json!({ "enabled": flag_enabled(&flag_path(&engine)) })).into_response()
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/activity/check", post(check))
        .route("/api/activity/cancel", post(cancel))
        .route("/api/activity/status", get(status))
}
