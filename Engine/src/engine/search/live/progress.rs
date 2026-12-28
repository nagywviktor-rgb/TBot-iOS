use super::{SearchObj, SearchState};
use crate::engine::search::library::write::Observed;
use crate::engine::search::util::{iso_now, js_string, now_ms, parse_date, truthy, Row};
use crate::engine::{shared, Shared};
use crate::log::log;
use indexmap::{IndexMap, IndexSet};
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub fn create_source_state() -> Row {
    json!({
        "status": "searching", "found": 0, "logFound": 0, "observedResults": 0, "new": 0,
        "savedPerSecond": 0, "savedPerMinute": 0, "activeTasks": 0, "taskCount": 0,
        "queuedAt": null, "startedAt": null, "firstResultAt": null, "lastResultAt": null, "finishedAt": null,
        "startupDelayMs": 0, "firstResultDelayMs": 0, "elapsedMs": 0, "resultsPerSecond": 0, "resultsPerMinute": 0,
        "engine": null, "attempts": 0, "retryDelayMs": 0, "cooldownUntil": null, "lastErrorKind": null,
        "skippedReason": null, "errors": []
    })
    .as_object()
    .cloned()
    .unwrap_or_default()
}

fn date_of(src: &Row, key: &str) -> Option<i64> {
    src.get(key).and_then(Value::as_str).and_then(parse_date)
}

pub(super) fn num_of(src: &Row, key: &str) -> f64 {
    crate::engine::search::util::number_or_zero(src.get(key))
}

pub(super) fn f64_json(n: f64) -> Value {
    crate::engine::search::util::json_num(n)
}

pub fn refresh_rate(src: &mut Row) {
    let now = now_ms();
    let queued = date_of(src, "queuedAt");
    let start = date_of(src, "startedAt").or_else(|| date_of(src, "firstResultAt"));
    let end = date_of(src, "finishedAt")
        .filter(|e| *e != 0)
        .unwrap_or(now);
    let elapsed = start.map(|s| (end - s).max(0)).unwrap_or(0) as f64;
    let first = date_of(src, "firstResultAt");
    let seconds = elapsed / 1000.0;
    let results = num_of(src, "observedResults");
    let saved = num_of(src, "new");
    let startup = match (queued, start) {
        (Some(q), Some(s)) => (s - q).max(0) as f64,
        _ => 0.0,
    };
    let first_delay = match (start, first) {
        (Some(s), Some(f)) => (f - s).max(0) as f64,
        _ => 0.0,
    };
    let rps = if seconds > 0.0 {
        results / seconds
    } else {
        0.0
    };
    let sps = if seconds > 0.0 { saved / seconds } else { 0.0 };
    src.insert("startupDelayMs".into(), f64_json(startup));
    src.insert("firstResultDelayMs".into(), f64_json(first_delay));
    src.insert("elapsedMs".into(), f64_json(elapsed));
    src.insert("resultsPerSecond".into(), f64_json(rps));
    src.insert("resultsPerMinute".into(), f64_json(rps * 60.0));
    src.insert("savedPerSecond".into(), f64_json(sps));
    src.insert("savedPerMinute".into(), f64_json(sps * 60.0));
}

pub fn source_snapshot(src: &Row) -> Value {
    let mut copy = src.clone();
    refresh_rate(&mut copy);
    let round = |v: f64, f: f64| (v * f).round() / f;
    let tenth = |ms: f64| (ms / 100.0).round() / 10.0;
    let startup = tenth(num_of(&copy, "startupDelayMs"));
    let first = tenth(num_of(&copy, "firstResultDelayMs"));
    let elapsed = tenth(num_of(&copy, "elapsedMs"));
    let rps = round(num_of(&copy, "resultsPerSecond"), 1000.0);
    let rpm = round(num_of(&copy, "resultsPerMinute"), 10.0);
    let sps = round(num_of(&copy, "savedPerSecond"), 1000.0);
    let spm = round(num_of(&copy, "savedPerMinute"), 10.0);
    copy.insert("startupDelaySeconds".into(), f64_json(startup));
    copy.insert("firstResultDelaySeconds".into(), f64_json(first));
    copy.insert("elapsedSeconds".into(), f64_json(elapsed));
    copy.insert("resultsPerSecond".into(), f64_json(rps));
    copy.insert("resultsPerMinute".into(), f64_json(rpm));
    copy.insert("savedPerSecond".into(), f64_json(sps));
    copy.insert("savedPerMinute".into(), f64_json(spm));
    Value::Object(copy)
}

pub(super) fn ensure_source<'a>(state: &'a mut SearchState, name: &str) -> &'a mut Row {
    state
        .sources
        .entry(name.to_string())
        .or_insert_with(create_source_state)
}

pub(super) fn finalize_undispatched(state: &mut SearchState, reason: impl Fn(&str) -> String) {
    for (name, src) in state.sources.iter_mut() {
        if src.get("status").and_then(Value::as_str) != Some("searching")
            || num_of(src, "taskCount") > 0.0
        {
            continue;
        }
        src.insert("status".into(), json!("skipped"));
        src.insert("lastErrorKind".into(), json!("no_keyword"));
        src.insert("skippedReason".into(), json!(reason(name)));
        src.insert("finishedAt".into(), json!(iso_now()));
        refresh_rate(src);
    }
}

pub(super) fn recalculate_total(state: &mut SearchState) {
    state.torrents_found = state
        .sources
        .values()
        .map(|s| num_of(s, "found") as i64)
        .sum();
}

pub(super) fn record_pull(obj: &SearchObj, source_name: &str, torrent: &Row, observed: &Observed) {
    let mut state = obj.state.lock();
    if state.is_cancelled {
        return;
    }
    let effective = if !source_name.is_empty() {
        source_name.to_string()
    } else {
        let s = js_string(torrent.get("source").filter(|v| truthy(v)));
        if s.is_empty() {
            "Unknown".into()
        } else {
            s
        }
    };
    let now = iso_now();
    let observed_results;
    {
        let src = ensure_source(&mut state, &effective);
        if !truthy(src.get("startedAt").unwrap_or(&Value::Null)) {
            src.insert("startedAt".into(), json!(now));
        }
        if !truthy(src.get("firstResultAt").unwrap_or(&Value::Null)) {
            src.insert("firstResultAt".into(), json!(now));
        }
        src.insert("lastResultAt".into(), json!(now));
        observed_results = num_of(src, "observedResults") + 1.0;
        src.insert("observedResults".into(), f64_json(observed_results));
    }

    let key = result_identity(torrent, observed.info_hash.as_deref()).unwrap_or_else(|| {
        format!(
            "row:{}",
            crate::engine::search::util::number_string(observed_results)
        )
    });
    let fresh = state
        .seen_by_source
        .entry(effective.clone())
        .or_default()
        .insert(key);
    let src = ensure_source(&mut state, &effective);
    if fresh {
        let found = num_of(src, "found") + 1.0;
        src.insert("found".into(), f64_json(found));
        if observed.is_new {
            let n = num_of(src, "new") + 1.0;
            src.insert("new".into(), f64_json(n));
        }
    }
    refresh_rate(src);
    recalculate_total(&mut state);
}

pub(super) fn result_identity(torrent: &Row, info_hash: Option<&str>) -> Option<String> {
    if let Some(hash) = info_hash.filter(|hash| !hash.is_empty()) {
        return Some(hash.to_string());
    }
    let magnet = js_string(torrent.get("magnet_link").filter(|v| !v.is_null()))
        .trim()
        .to_string();
    if !magnet.is_empty() {
        return Some(magnet);
    }
    let title = torrent.get("title").filter(|v| truthy(v))?;
    Some(format!(
        "{}|{}",
        js_string(Some(title)),
        js_string(
            torrent
                .get("size_bytes")
                .filter(|v| truthy(v))
                .or(Some(&json!(0)))
        )
    ))
}

pub(super) fn split_sources(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn merge_source_lists(values: &[&str]) -> String {
    let mut out: Vec<String> = Vec::new();
    for value in values {
        for s in split_sources(value) {
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out.join(",")
}

pub async fn build_merged_holding_items(
    engine: &Shared,
    obj: &SearchObj,
) -> Result<Vec<Value>, String> {
    let held: Vec<Row> = obj.holding.lock().clone();
    let mut by_hash: IndexMap<String, Row> = IndexMap::new();
    for torrent in held {
        let hash = js_string(torrent.get("info_hash").filter(|v| truthy(v))).to_lowercase();
        if hash.is_empty() {
            continue;
        }
        let incoming = js_string(torrent.get("source").filter(|v| truthy(v)));
        match by_hash.get_mut(&hash) {
            Some(existing) => {
                let merged = merge_source_lists(&[&js_string(existing.get("source")), &incoming]);
                existing.insert("source".into(), json!(merged));
            }
            None => {
                let mut row = torrent;
                row.insert("source".into(), json!(merge_source_lists(&[&incoming])));
                by_hash.insert(hash, row);
            }
        }
    }
    let mut hashes: IndexSet<String> = obj.state.lock().fetched_hashes.keys().cloned().collect();
    for hash in by_hash.keys() {
        if !hashes.contains(hash) {
            hashes.insert(hash.clone());
        }
    }
    let hashes: Vec<String> = hashes.into_iter().collect();
    let mut rows: Vec<Value> = Vec::new();
    for chunk in hashes.chunks(200) {
        let sql = format!(
            "SELECT * FROM torrents WHERE info_hash IN ({})",
            vec!["?"; chunk.len()].join(",")
        );
        for mut row in engine
            .db
            .all(&sql, chunk.iter().map(|h| json!(h)).collect())
            .await?
        {
            let hash = js_string(row.get("info_hash").filter(|v| truthy(v))).to_lowercase();
            if let Some(held) = by_hash.get(&hash) {
                let merged = merge_source_lists(&[
                    &js_string(row.get("source").filter(|v| truthy(v))),
                    &js_string(held.get("source")),
                ]);
                row.insert("source".into(), json!(merged));
            }
            rows.push(Value::Object(row));
        }
    }
    rows.extend(by_hash.into_values().map(Value::Object));

    match shared::call(
        "release-identity.mergeRows",
        Value::Array(vec![Value::Array(rows)]),
    )
    .await?
    {
        Value::Array(merged) => Ok(merged),
        _ => Ok(vec![]),
    }
}

pub(super) fn history_record(
    obj: &SearchObj,
    category: &str,
    sources_param: &str,
    new_torrents: i64,
) -> Value {
    let state = obj.state.lock();
    let holding = obj.holding.lock();
    let mut items: IndexMap<String, Value> = IndexMap::new();
    for item in holding.iter() {
        let hash = js_string(item.get("info_hash").filter(|v| truthy(v)))
            .to_lowercase()
            .trim()
            .to_string();
        if hash.is_empty() {
            continue;
        }
        for source in split_sources(&js_string(item.get("source").filter(|v| truthy(v)))) {
            let key = format!("{source}\n{hash}");
            items.entry(key).or_insert_with(|| {
                let or = |k: &str, d: Value| item.get(k).cloned().filter(truthy).unwrap_or(d);
                json!({
                    "source": source, "info_hash": hash,
                    "title": or("title", json!("")), "size_bytes": or("size_bytes", json!(0)), "size_text": or("size_text", json!("")),
                    "category": or("category", json!("")), "published_date": or("published_date", Value::Null),
                    "observed_at": or("observed_at", Value::Null), "source_task_started_at": or("source_task_started_at", Value::Null),
                })
            });
        }
    }
    let mut source_hashes: IndexMap<String, IndexMap<String, ()>> = IndexMap::new();
    for item in items.values() {
        source_hashes
            .entry(js_string(item.get("source")))
            .or_default()
            .insert(js_string(item.get("info_hash")), ());
    }
    let mut hash_sources: IndexMap<String, IndexMap<String, ()>> = IndexMap::new();
    for (source, hashes) in &source_hashes {
        for hash in hashes.keys() {
            hash_sources
                .entry(hash.clone())
                .or_default()
                .insert(source.clone(), ());
        }
    }
    let mut per_source = Map::new();
    for (source, src) in &state.sources {
        let hashes = source_hashes.get(source).cloned().unwrap_or_default();
        let metric = source_snapshot(src);
        let m = |k: &str| metric.get(k).cloned().filter(truthy);
        let unique = hashes
            .keys()
            .filter(|h| hash_sources.get(*h).map(|s| s.len()).unwrap_or(0) == 1)
            .count();
        per_source.insert(
            source.clone(),
            json!({
                "status": m("status").unwrap_or(json!("unknown")),
                "pulledResults": m("observedResults").unwrap_or(json!(0)),
                "resultsPerSecond": m("resultsPerSecond").unwrap_or(json!(0)),
                "resultsPerMinute": m("resultsPerMinute").unwrap_or(json!(0)),
                "elapsedSeconds": m("elapsedSeconds").unwrap_or(json!(0)),
                "logFound": m("logFound").unwrap_or(json!(0)),
                "savedOrMerged": m("new").unwrap_or(json!(0)),
                "rawHashCount": hashes.len(),
                "uniqueHashCount": unique,
                "sharedHashCount": hashes.len().saturating_sub(unique),
                "startupDelaySeconds": m("startupDelaySeconds").unwrap_or(json!(0)),
                "firstResultDelaySeconds": m("firstResultDelaySeconds").unwrap_or(json!(0)),
                "savedPerSecond": m("savedPerSecond").unwrap_or(json!(0)),
                "savedPerMinute": m("savedPerMinute").unwrap_or(json!(0)),
                "error": m("error").unwrap_or(Value::Null),
                "errors": metric.get("errors").filter(|e| e.is_array()).cloned().unwrap_or(json!([])),
                "timedOut": metric.get("timedOut").map(truthy).unwrap_or(false),
                "partial": metric.get("partial").map(truthy).unwrap_or(false),
                "coverage": m("coverage").unwrap_or(Value::Null),
                "taskCount": m("taskCount").unwrap_or(json!(0)),
                "queuedAt": m("queuedAt").unwrap_or(Value::Null),
                "startedAt": m("startedAt").unwrap_or(Value::Null),
                "firstResultAt": m("firstResultAt").unwrap_or(Value::Null),
                "lastResultAt": m("lastResultAt").unwrap_or(Value::Null),
                "finishedAt": m("finishedAt").unwrap_or(Value::Null),
            }),
        );
    }
    let mut pairs: IndexMap<(String, String), i64> = IndexMap::new();
    for sources in hash_sources.values() {
        let mut names: Vec<String> = sources.keys().cloned().collect();
        crate::engine::search::library::js_sort_strings(&mut names);
        for i in 0..names.len() {
            for j in i + 1..names.len() {
                *pairs
                    .entry((names[i].clone(), names[j].clone()))
                    .or_insert(0) += 1;
            }
        }
    }
    let mut overlaps: Vec<(i64, Value)> = pairs
        .into_iter()
        .map(|((a, b), shared)| {
            let size = |s: &str| source_hashes.get(s).map(|h| h.len()).unwrap_or(0) as f64;
            let pct = |s: &str| if size(s) > 0.0 { shared as f64 / size(s) } else { 0.0 };
            (shared, json!({ "sourceA": a, "sourceB": b, "sharedHashes": shared, "pctOfA": pct(&a), "pctOfB": pct(&b) }))
        })
        .collect();
    overlaps.sort_by_key(|x| std::cmp::Reverse(x.0));
    json!({
        "id": obj.id,
        "query": state.query,
        "category": if state.category.is_empty() { category } else { &state.category },
        "sourcesParam": if state.sources_param.is_empty() { sources_param } else { &state.sources_param },
        "startedAt": state.started_at,
        "finishedAt": iso_now(),
        "totalTasks": state.total_tasks,
        "completedTasks": state.completed_tasks,
        "logTorrentsFound": state.torrents_found,
        "newTorrents": if new_torrents != 0 { new_torrents } else { state.new_torrents },
        "translationInfo": state.translation_info.clone().unwrap_or(Value::Null),
        "sources": per_source,
        "pairOverlaps": overlaps.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        "items": items.into_values().collect::<Vec<_>>(),
    })
}

pub(super) async fn write_history(
    engine: &Shared,
    obj: &Arc<SearchObj>,
    category: &str,
    sources_param: &str,
    new_torrents: i64,
) {
    let path = engine.paths.engine.join("live-search-history.jsonl");
    let (obj, category, sources_param) =
        (obj.clone(), category.to_string(), sources_param.to_string());

    let result = tokio::task::spawn_blocking(move || {
        let record = history_record(&obj, &category, &sources_param, new_torrents);
        let line = format!("{}\n", serde_json::to_string(&record).unwrap_or_default());
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()))
    })
    .await
    .unwrap_or_else(|error| Err(std::io::Error::other(error.to_string())));
    if let Err(error) = result {
        log(format!(
            "[Live Search History] Failed to write history record: {error}"
        ));
    }
}
