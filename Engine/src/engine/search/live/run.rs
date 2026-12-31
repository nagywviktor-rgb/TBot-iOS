use super::progress::{
    ensure_source, f64_json, num_of, recalculate_total, record_pull, refresh_rate, result_identity,
};
use super::SearchObj;
use crate::engine::search::library::write::{
    with_context, LiveContext, Observed, ObservedFn, Stats,
};
use crate::engine::search::scheduler::{is_rate_limit_error, Hooks, SnapshotHook, SCHEDULER};
use crate::engine::search::sources;
use crate::engine::search::task::{CrawlError, CrawlResult, Signal};
use crate::engine::search::util::{iso_now, truthy, Row};
use crate::engine::search::Log;
use crate::engine::Shared;
use futures::future::BoxFuture;
use futures::FutureExt;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;

pub(super) fn source_timeout_ms(source: &str) -> u64 {
    match source {
        "AList" => 15_000,
        "Knaben" => 30_000,
        "Mini4k" => 45_000,
        "BitSearch API" => 30_000,
        "BT4G" => 12_000,
        // Up to three sequential listing pages plus room for a slow retry.
        "LimeTorrents" => 50_000,
        "SeedHub" => 35_000,
        "Torrent Claw (VIP)" => 25_000,
        "WatchSoMuch" => 35_000,
        "Torrentela" if crate::web::uses_session(source) => crate::web::TORRENTELA_IDLE_MS,
        "Torrentela" => 15_000,
        _ => 300_000,
    }
}

pub(super) type SourceRun =
    Arc<dyn Fn(Log, Signal) -> BoxFuture<'static, CrawlResult<usize>> + Send + Sync>;

pub(super) struct PlannedTask {
    pub(super) name: String,
    pub(super) run: SourceRun,
}

fn update_engine_state(
    obj: &Option<Arc<SearchObj>>,
    source: &str,
    snapshot: Value,
    updates: Value,
) {
    let Some(obj) = obj else { return };
    let mut state = obj.state.lock();
    let src = ensure_source(&mut state, source);
    src.insert(
        "cooldownUntil".into(),
        snapshot
            .get("cooldownUntil")
            .cloned()
            .filter(truthy)
            .unwrap_or(Value::Null),
    );
    src.insert("engine".into(), snapshot);
    if let Some(map) = updates.as_object() {
        for (k, v) in map {
            src.insert(k.clone(), v.clone());
        }
    }
    refresh_rate(src);
}

fn snapshot_hook(obj: &Option<Arc<SearchObj>>, source: &str, updates: Value) -> SnapshotHook {
    let (obj, source) = (obj.clone(), source.to_string());
    Arc::new(move |snapshot| update_engine_state(&obj, &source, snapshot, updates.clone()))
}

fn push_error(src: &mut Row, entry: Value) {
    let mut errors = src
        .get("errors")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    errors.push(entry);
    if errors.len() > 10 {
        errors = errors.split_off(errors.len() - 10);
    }
    src.insert("errors".into(), Value::Array(errors));
}

pub(super) fn found_count_from_log(message: &str) -> Option<i64> {
    crate::re!(r"(?i)(?:Found|processing search results.*?Saving|saved)\s+([0-9]+)\s*(?:unique\s+)?(?:matches|torrents|results|torrent releases|new torrents|subjects|result links|links|entries|cloud resources|releases|items)")
        .captures(message)
        .and_then(|c| c[1].parse().ok())
}

struct Failure {
    message: String,
    cancelled: bool,
    not_configured: bool,
    rate_limited: bool,
    timed_out: bool,
}

impl Failure {
    fn of(err: &CrawlError) -> Self {
        let message = err.message.clone();
        Failure {
            cancelled: err.code_is("TBOT_CANCELLED"),
            not_configured: crate::re!(r"(?i)not configured").is_match(&message),

            rate_limited: is_rate_limit_error(err)
                || crate::re!(r"(?i)cooling down").is_match(&message),
            timed_out: err.code_is("ETIMEDOUT")
                || crate::re!(r"(?i)hard-timeout|timed out|deadline exceeded|timeout of")
                    .is_match(&message),
            message,
        }
    }
}

fn finished_status(src: &mut Row) -> &'static str {
    let status = src.get("status").and_then(Value::as_str).unwrap_or("");
    let kind = src
        .get("lastErrorKind")
        .and_then(Value::as_str)
        .unwrap_or("");
    let has_errors = src
        .get("errors")
        .and_then(Value::as_array)
        .is_some_and(|errors| errors.iter().any(|e| e["retrying"] != true));
    let timed_out = src.get("timedOut").map(truthy).unwrap_or(false);
    if src
        .get("coverage")
        .and_then(|c| c.get("skipped"))
        .map(truthy)
        .unwrap_or(false)
    {
        let reason = src
            .get("coverage")
            .and_then(|c| c.get("reason"))
            .cloned()
            .unwrap_or(Value::Null);
        src.insert("skippedReason".into(), reason);
        "skipped"
    } else if num_of(src, "found") > 0.0 {
        "completed"
    } else if status == "cooldown" || kind == "rate_limited" {
        "cooldown"
    } else if kind == "not_configured" {
        "skipped"
    } else if status == "failed"
        || status == "skipped"
        || kind == "failed"
        || timed_out
        || has_errors
    {
        "failed"
    } else {
        "completed"
    }
}

fn storage_observer(
    obj: Option<Arc<SearchObj>>,
    source: String,
) -> Arc<dyn Fn(Stats) + Send + Sync> {
    Arc::new(move |stats| {
        let Some(obj) = obj.as_ref() else { return };
        let mut state = obj.state.lock();
        if state.is_cancelled || state.is_finished {
            return;
        }
        let src = ensure_source(&mut state, &source);
        for (key, n) in [
            ("validated", stats.inserted + stats.known + stats.failed),
            ("alreadyKnown", stats.known),
            ("committed", stats.inserted + stats.updated),
            ("rejected", stats.rejected),
            ("storageFailed", stats.failed),
        ] {
            let total = num_of(src, key) + n as f64;
            src.insert(key.into(), f64_json(total));
        }
    })
}

fn settle(obj: &SearchObj, source: &str, saved: usize, failure: Option<Failure>) {
    let mut state = obj.state.lock();
    if state.is_cancelled || state.is_finished {
        return;
    }
    state.completed_tasks += 1;

    state.new_torrents += saved as i64;

    let Some(src) = state.sources.get_mut(source) else {
        return;
    };
    let active = num_of(src, "activeTasks") - 1.0;
    src.insert("activeTasks".into(), f64_json(active));
    let last = active <= 0.0;
    if num_of(src, "storageFailed") > 0.0 {
        let partial = num_of(src, "found") > 0.0;
        src.insert("partial".into(), json!(partial));
        src.insert(
            "error".into(),
            json!("Some results could not be stored on this device. Check free space and retry."),
        );
        src.insert("lastErrorKind".into(), json!("local_storage"));
        if last {
            src.insert(
                "status".into(),
                json!(if partial { "completed" } else { "failed" }),
            );
            src.insert("finishedAt".into(), json!(iso_now()));
            refresh_rate(src);
        }
        return;
    }
    let Some(failure) = failure else {
        if last {
            let status = finished_status(src);
            src.insert("status".into(), json!(status));
            src.insert("finishedAt".into(), json!(iso_now()));
            refresh_rate(src);
        }
        return;
    };
    if failure.cancelled {
        if last {
            src.insert("status".into(), json!("cancelled"));
            src.insert("finishedAt".into(), json!(iso_now()));
            refresh_rate(src);
        }
        return;
    }
    let found = num_of(src, "found") > 0.0;
    if last {
        let status = if failure.not_configured {
            "skipped"
        } else if found {
            "completed"
        } else {
            "failed"
        };
        src.insert("status".into(), json!(status));
        src.insert("finishedAt".into(), json!(iso_now()));
        refresh_rate(src);
    }
    src.insert("error".into(), json!(failure.message));
    let kind = if failure.not_configured {
        "not_configured"
    } else if failure.rate_limited {
        "rate_limited"
    } else {
        "failed"
    };
    src.insert("lastErrorKind".into(), json!(kind));
    if failure.not_configured {
        src.insert("skippedReason".into(), json!(failure.message));
    }
    push_error(
        src,
        json!({ "at": iso_now(), "message": failure.message, "timedOut": failure.timed_out }),
    );

    if failure.timed_out {
        src.insert("timedOut".into(), json!(true));
        src.insert("partial".into(), json!(true));
    }
    if failure.rate_limited {
        src.insert(
            "status".into(),
            json!(if found { "completed" } else { "cooldown" }),
        );
    }
}

pub(super) async fn run_task(
    engine: Shared,
    obj: Option<Arc<SearchObj>>,
    task: PlannedTask,
) -> usize {
    let source = task.name.clone();
    if obj.as_ref().is_some_and(|o| o.is_cancelled()) {
        return 0;
    }
    let log_obj = obj.clone();
    let log_source = source.clone();
    let log: Log = Arc::new(move |message: &str| {
        crate::log::log(format!("[On-Demand Search] [{log_source}] {message}"));
        if let Some(obj) = &log_obj {
            if let Some(count) = found_count_from_log(message) {
                let mut state = obj.state.lock();
                if let Some(src) = state.sources.get_mut(&log_source) {
                    let n = num_of(src, "logFound") + count as f64;
                    src.insert("logFound".into(), f64_json(n));
                }
                recalculate_total(&mut state);
            }
        }
    });

    let progressive = sources::additional::ADDITIONAL_SOURCES.contains(&source.as_str());

    let timeout = if progressive {
        30 * 60 * 1000
    } else {
        source_timeout_ms(&source)
    };
    let (retry_obj, retry_source) = (obj.clone(), source.clone());
    let (cooldown_obj, cooldown_source) = (obj.clone(), source.clone());
    let hooks = Hooks {
        signal: obj.as_ref().map(|o| o.abort.clone()),
        timeout_ms: timeout,
        on_queue: Some(snapshot_hook(&obj, &source, json!({ "status": "queued" }))),
        on_start: Some(snapshot_hook(
            &obj,
            &source,
            json!({ "status": "searching" }),
        )),
        on_retry: Some(Arc::new(move |attempt, delay_ms, error| {
            if let Some(obj) = &retry_obj {
                let mut state = obj.state.lock();
                let src = ensure_source(&mut state, &retry_source);
                push_error(
                    src,
                    json!({ "at": iso_now(), "message": error, "timedOut": crate::re!(r"(?i)hard-timeout").is_match(&error), "retrying": true, "attempt": attempt, "delayMs": delay_ms }),
                );
            }
            update_engine_state(
                &retry_obj,
                &retry_source,
                SCHEDULER.snapshot(&retry_source),
                json!({ "status": "retrying", "attempts": attempt, "retryDelayMs": delay_ms, "lastErrorKind": "retryable", "error": error }),
            );
            crate::log::log(format!("[On-Demand Search] [{retry_source}] Retry {attempt} in {delay_ms}ms after: {error}"));
        })),
        on_cooldown: Some(Arc::new(move |snapshot, err| {
            update_engine_state(
                &cooldown_obj,
                &cooldown_source,
                snapshot,
                json!({ "status": "cooldown", "lastErrorKind": "rate_limited", "skippedReason": err.message, "error": err.message }),
            )
        })),
        on_finish: Some(snapshot_hook(&obj, &source, json!({}))),
    };

    let committed_inserts = Arc::new(Mutex::new(HashSet::<String>::new()));
    let attempt = {
        let (run, obj, source, engine, inserted) = (
            task.run.clone(),
            obj.clone(),
            source.clone(),
            engine.clone(),
            committed_inserts.clone(),
        );
        move |signal: Signal| -> BoxFuture<'static, CrawlResult<usize>> {
            let (run, obj, source, engine, log, inserted) = (
                run.clone(),
                obj.clone(),
                source.clone(),
                engine.clone(),
                log.clone(),
                inserted.clone(),
            );
            async move {
                if obj.as_ref().is_some_and(|o| o.is_cancelled()) {
                    return Ok(0);
                }
                let started_at = obj.as_ref().and_then(|obj| mark_searching(obj, &source));
                let cancel_obj = obj.clone();
                let cancel_signal = signal.clone();
                let context = Arc::new(LiveContext {
                    checkpoints: obj
                        .as_ref()
                        .map(|o| o.checkpoints.clone())
                        .unwrap_or_default(),
                    source: source.clone(),
                    affected_hashes: Mutex::new(HashSet::new()),
                    holding: obj
                        .as_ref()
                        .map(|o| o.holding.clone())
                        .or_else(|| Some(Arc::new(Mutex::new(Vec::new())))),
                    pending: obj.as_ref().map(|o| o.pending.clone()),
                    observed_at: iso_now(),
                    source_started_at: started_at,

                    is_cancelled: Arc::new(move || {
                        cancel_signal.aborted()
                            || cancel_obj.as_ref().is_some_and(|o| o.is_cancelled())
                    }),
                    on_observed: Some(observer(
                        &engine,
                        obj.clone(),
                        &source,
                        signal.clone(),
                        inserted,
                    )),
                    on_partial: {
                        let (obj, name) = (obj.clone(), source.clone());
                        Arc::new(move |reason| {
                            if let Some(obj) = &obj {
                                let mut state = obj.state.lock();
                                if state.is_cancelled || state.is_finished {
                                    return;
                                }
                                let src = ensure_source(&mut state, &name);
                                src.insert("partial".into(), json!(true));
                                src.insert(
                                    "coverage".into(),
                                    json!({"partial":true,"reason":reason}),
                                );
                            }
                        })
                    },
                    on_storage: storage_observer(obj.clone(), source.clone()),
                });
                let work = run(log, signal.clone());
                let count = if progressive {
                    with_context(
                        context.clone(),
                        crate::engine::search::task::with_fetch_progress_timeout(
                            &source,
                            source_timeout_ms(&source),
                            &signal,
                            work,
                        ),
                    )
                    .await?
                } else {
                    with_context(context.clone(), work).await?
                };
                signal.throw_if_aborted()?;
                if let Some(obj) = &obj {
                    let mut state = obj.state.lock();
                    if !state.is_cancelled {
                        for hash in context.affected_hashes.lock().iter() {
                            state.fetched_hashes.insert(hash.clone(), ());
                        }
                    }
                }
                Ok(count)
            }
            .boxed()
        }
    };

    let result = SCHEDULER.run(&source, Arc::new(attempt), hooks).await;
    let committed = committed_inserts.lock().len();
    let (saved, failure) = match result {
        Ok(count) => (count.max(committed), None),
        Err(err) => {
            let failure = Failure::of(&err);
            if !failure.cancelled {
                crate::log::log(format!(
                    "[On-Demand Search] Task for {source} failed: {}",
                    err.message
                ));
            }
            (committed, Some(failure))
        }
    };
    if let Some(obj) = &obj {
        settle(obj, &source, saved, failure);
    }
    saved
}

fn mark_searching(obj: &SearchObj, source: &str) -> Option<String> {
    let mut state = obj.state.lock();
    let src = ensure_source(&mut state, source);
    if !truthy(src.get("startedAt").unwrap_or(&Value::Null)) {
        src.insert("startedAt".into(), json!(iso_now()));
    }
    src.insert("status".into(), json!("searching"));
    src.insert("retryDelayMs".into(), json!(0));
    refresh_rate(src);
    src.get("startedAt")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn observer(
    _engine: &Shared,
    obj: Option<Arc<SearchObj>>,
    source: &str,
    signal: Signal,
    inserted: Arc<Mutex<HashSet<String>>>,
) -> ObservedFn {
    let source = source.to_string();
    Arc::new(move |torrent: &Row, meta: &Observed| {
        if meta.is_new {
            inserted
                .lock()
                .insert(result_identity(torrent, meta.info_hash.as_deref()).unwrap_or_default());
        }
        if signal.aborted() {
            return;
        }
        let name = if meta.source.is_empty() {
            source.clone()
        } else {
            meta.source.clone()
        };
        if let Some(obj) = &obj {
            record_pull(obj, &name, torrent, meta);
        }
    })
}

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn an_empty_success_after_a_retry_is_not_a_failure() {
        let mut src = json!({
            "status":"searching", "found":0, "lastErrorKind":"retryable",
            "errors":[{"message":"Temporary connection failure","retrying":true}]
        })
        .as_object()
        .unwrap()
        .clone();
        assert_eq!(finished_status(&mut src), "completed");
        src.insert(
            "errors".into(),
            json!([{"retrying":true},{"message":"HTTP 403"}]),
        );
        assert_eq!(finished_status(&mut src), "failed");
        assert!(Failure::of(&CrawlError::new("Request timed out")).timed_out);
    }
}
