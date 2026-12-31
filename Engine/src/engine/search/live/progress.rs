use super::{SearchObj, SearchState};
use crate::engine::search::library::write::Observed;
use crate::engine::search::util::{iso_now, js_string, now_ms, parse_date, truthy, Row};
use crate::engine::{shared, Shared};
use indexmap::{IndexMap, IndexSet};
use serde_json::{json, Map, Value};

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
    // A repeat can change size, evidence or identity without changing the count.
    state.results_revision += 1;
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
    let scope = obj.private_scope.as_deref().unwrap_or_default();
    let alias = obj.state.lock().alias.clone();
    let held: Vec<Row> = obj.holding.lock().clone();
    let mut by_hash: IndexMap<String, Row> = IndexMap::new();
    for torrent in held {
        if !crate::engine::search::sources::alist::visible(&torrent, scope) {
            continue;
        }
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
            if !crate::engine::search::sources::alist::visible(&row, scope) {
                continue;
            }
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
    rows.extend(
        obj.pending
            .lock()
            .iter()
            .filter(|row| crate::engine::search::sources::alist::visible(row, scope))
            .cloned()
            .map(Value::Object),
    );
    if alias.release_year.is_some() {
        for row in rows.iter_mut().filter_map(Value::as_object_mut) {
            crate::engine::search::library::write::apply_alias(row, &alias);
        }
    }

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

// Do not build or persist a catalogue of individual releases. The optional
// record contains the typed query and per-source counters, never links or cookies.
pub(super) fn write_history(engine: &Shared, obj: &SearchObj) {
    engine.diagnostics.history(|| {
        let state=obj.state.lock();
        let sources:Map<String,Value>=state.sources.iter().map(|(source,v)| {
            (source.clone(),json!({"status":v.get("status"),"observed":v.get("observedResults"),
                "saved":v.get("new"),"elapsedMs":v.get("elapsedMs"),"partial":v.get("partial")}))
        }).collect();
        json!({"query":state.query.chars().take(200).collect::<String>(),"finishedAt":iso_now(),"sources":sources})
    });
}
