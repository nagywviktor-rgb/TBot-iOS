//! Immutable, bounded mobile windows. Never hold a SQLite reader across UI calls.
use super::{param, Params};
use crate::engine::Shared;
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_secs(5 * 60);
const MAX_WINDOWS: usize = 5;
const MAX_BYTES: usize = 32 * 1024 * 1024;
const GROUPS: [&str; 2] = ["recommended", "uncertain"];

#[derive(Default)]
struct Windows(Mutex<IndexMap<String, Arc<Window>>>);

struct Window {
    key: Vec<(String, String)>,
    scope: String,
    groups: [Vec<Value>; 2],
    bytes: usize,
    created: Instant,
    limited: bool,
    complete: bool,
}

fn key(params: &Params) -> Vec<(String, String)> {
    let mut keys: Vec<_> = params
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "cursor" | "limit" | "offset"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    keys.sort_unstable();
    keys
}

pub(crate) fn clear(engine: &Shared) {
    if let Some(w) = engine.existing_ext::<Windows>() {
        w.0.lock().clear();
    }
}

fn page(
    window: &Window,
    version: &str,
    group: Option<usize>,
    offset: usize,
    limit: usize,
) -> Value {
    let mut result =
        json!({"version":version, "scanLimited":window.limited, "searchComplete":window.complete});
    for (i, name) in GROUPS.iter().enumerate() {
        if group.is_some_and(|g| g != i) {
            continue;
        }
        let rows = &window.groups[i];
        let end = offset.saturating_add(limit).min(rows.len());
        let cursor = (end < rows.len()).then(|| format!("{version}.{i}.{end}"));
        result[*name] = json!({"items": &rows[offset..end], "total": rows.len(), "next":cursor});
    }
    result
}

pub(super) fn next(engine: &Shared, params: &Params, scope: &str, limit: usize) -> Value {
    let stale = || json!({"stale":true});
    let mut parts = param(params, "cursor").split('.');
    let (Some(version), Some(group), Some(offset), None) = (
        parts.next(),
        parts.next().and_then(|s| s.parse::<usize>().ok()),
        parts.next().and_then(|s| s.parse::<usize>().ok()),
        parts.next(),
    ) else {
        return stale();
    };
    let cache = engine.ext(Windows::default);
    let entry = {
        let mut windows = cache.0.lock();
        windows.retain(|_, w| w.created.elapsed() < TTL && w.scope == scope);
        windows.get(version).cloned()
    };
    let Some(w) = entry else { return stale() };
    if w.key != key(params) || w.groups.get(group).is_none_or(|g| offset >= g.len()) {
        return stale();
    }
    page(&w, version, Some(group), offset, limit)
}

// Keep only fields displayed by the mobile list. Resolving a release always rereads
// its stable id from SQLite and revalidates its account.
pub(super) fn first(
    engine: &Shared,
    params: &Params,
    scope: &str,
    items: Vec<Value>,
    limit: usize,
    limited: bool,
    complete: bool,
) -> Value {
    let mut window = Window {
        key: key(params),
        scope: scope.into(),
        groups: Default::default(),
        bytes: 0,
        created: Instant::now(),
        limited,
        complete,
    };
    let omitted: Vec<_> = param(params, "emptySources")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut ids = std::collections::HashSet::new();
    for mut item in items {
        let Some(row) = item.as_object_mut() else {
            continue;
        };
        let Some(id) = row.get("id").and_then(Value::as_i64) else {
            continue;
        };
        if !ids.insert(id) {
            continue;
        }
        if !omitted.is_empty() {
            let source = row
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let remaining: Vec<_> = source
                .split(',')
                .map(str::trim)
                .filter(|s| !omitted.contains(s))
                .collect();
            if remaining.is_empty() {
                continue;
            }
            row.insert("source".into(), json!(remaining.join(", ")));
        }
        row.retain(|k, _| {
            matches!(
                k.as_str(),
                "id" | "title"
                    | "size_bytes"
                    | "source"
                    | "magnet_link"
                    | "less_certain"
                    | "uncertainty_reason"
            )
        });
        // Account for Value/map storage as well as any large user-visible strings.
        window.bytes += 1024
            + row
                .values()
                .filter_map(Value::as_str)
                .map(str::len)
                .sum::<usize>();
        if window.bytes > MAX_BYTES {
            window.limited = true;
            window.bytes = MAX_BYTES;
            break;
        }
        window.groups[usize::from(item["less_certain"] == true)].push(item);
    }
    if param(params, "sortBy") == "size_bytes" {
        for group in &mut window.groups {
            group.sort_by_key(|row| {
                std::cmp::Reverse(row["size_bytes"].as_i64().unwrap_or_default())
            });
            if param(params, "order").eq_ignore_ascii_case("asc") {
                group.reverse();
            }
        }
    }
    let version = format!("{:032x}", rand::random::<u128>());
    let response = page(&window, &version, None, 0, limit);
    if window.groups.iter().any(|g| g.len() > limit) {
        let cache = engine.ext(Windows::default);
        let mut windows = cache.0.lock();
        windows.retain(|_, w| w.created.elapsed() < TTL && w.scope == scope);
        while !windows.is_empty()
            && (windows.len() >= MAX_WINDOWS
                || window.bytes + windows.values().map(|w| w.bytes).sum::<usize>() > MAX_BYTES)
        {
            windows.shift_remove_index(0);
        }
        windows.insert(version, Arc::new(window));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::fixture;

    #[tokio::test]
    async fn groups_are_independent_and_scoped() {
        let engine = fixture::engine().await;
        let p = Params::from([
            ("query".into(), "Fixture".into()),
            ("emptySources".into(), "Gone".into()),
        ]);
        let items=(0..8).map(|i|json!({"id":i,"source":if i==0 {"Gone"}else{"Good, Gone"},"less_certain":i%2==1,"title": "Example"})).collect();
        let a = first(&engine, &p, "account-1", items, 2, false, false);
        assert_eq!(a["recommended"]["total"], 3);
        assert_eq!(a["uncertain"]["total"], 4);
        for group in GROUPS {
            let mut params = p.clone();
            params.insert("cursor".into(), a[group]["next"].as_str().unwrap().into());
            let b = next(&engine, &params, "account-1", 2);
            assert_eq!(b[group]["items"][0]["source"], "Good");
            assert_eq!(
                b[group]["items"][0]["id"],
                if group == "recommended" { 6 } else { 5 }
            );
            assert_eq!(b["version"], a["version"]);
            params.insert("query".into(), "Other".into());
            assert_eq!(next(&engine, &params, "account-1", 2)["stale"], true);
        }
        let mut p = p;
        p.insert(
            "cursor".into(),
            a["recommended"]["next"].as_str().unwrap().into(),
        );
        assert_eq!(next(&engine, &p, "account-2", 2)["stale"], true);
        fixture::close(engine).await;
    }

    #[tokio::test]
    async fn mobile_windows_cross_five_thousand_without_repeating_or_skipping_ids() {
        let engine = fixture::engine().await;
        engine.db.run("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<5500)
            INSERT INTO torrents (title,clean_title,source,info_hash,magnet_link,size_bytes)
            SELECT 'Window '||i,'Window','SeedHub',printf('%040x',i),'magnet:?xt=urn:btih:'||printf('%040x',i),i FROM n",vec![]).await.unwrap();
        let base = "/api/torrents?grouped=1&sortBy=size_bytes&limit=200&enrich=0";
        let (status, mut res) = fixture::call(&engine, base, None).await;
        assert_eq!(status, 200, "{res}");
        assert_eq!(res["recommended"]["total"], 5500);
        assert_eq!(res["scanLimited"], false);
        let first = res["version"].clone();
        // Later inserts must not shift cursors on a page already being read.
        engine
            .db
            .run(
                "UPDATE torrents SET size_bytes=999999 WHERE size_bytes=1",
                vec![],
            )
            .await
            .unwrap();
        let mut expected = 5500;
        loop {
            assert_eq!(res["version"], first);
            let group = &res["recommended"];
            let rows = group["items"].as_array().unwrap();
            assert!(rows.len() <= 200);
            for item in rows {
                assert_eq!(item["size_bytes"], expected);
                expected -= 1;
            }
            let Some(c) = group["next"].as_str() else {
                break;
            };
            res = fixture::call(&engine, &format!("{base}&cursor={c}"), None)
                .await
                .1;
        }
        assert_eq!(expected, 0);
        fixture::close(engine).await;
    }

    #[tokio::test]
    async fn grouped_offline_catalogue_retrieves_variants_and_preserves_season_confidence() {
        let engine = fixture::engine().await;
        let examples = [
            "Matrix.1999.2160p.mkv",
            "It.Chapter.2.2019.1080p.mkv",
            "It.Chapter.One.2019.1080p.mkv",
            "千與千尋.2001.1080p.mkv",
            "無間道.2002.1080p.mkv",
            "無間道.2020.1080p.mkv",
            "Severance.S02E01.1080p.mkv",
            "Severance.S09E01.1080p.mkv",
            "猫.2020.1080p.mkv",
            "Dune.Part.II.2024.2160p.mkv",
            "The.Matrix.1999.1080p.mkv",
        ];
        for (i, title) in examples.iter().enumerate() {
            let hash = format!("{:040x}", i + 1);
            engine.db.run("INSERT INTO torrents (title,clean_title,source,info_hash,magnet_link,size_bytes) VALUES(?1,?1,'Knaben',?2,?3,2000000000)",
                vec![json!(title),json!(hash),json!(format!("magnet:?xt=urn:btih:{hash}"))]).await.unwrap();
        }
        let mut failures = vec![];
        for (q, y, i) in [
            ("The Matrix", 1999, 10),
            ("It Chapter Two", 2019, 1),
            ("千与千寻", 2001, 3),
            ("无间道", 2002, 4),
            ("Severance", 2022, 6),
            ("猫", 2020, 8),
            ("Dune: Part Two", 2024, 9),
        ] {
            let mut pick = json!({"title":q,"id":313,"year":y.to_string(),"mediaType":"movie"});
            if i == 6 {
                pick["mediaType"] = json!("tv");
                pick["seasonCount"] = json!(2);
            }
            let params = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("query", q)
                .append_pair("pick", &pick.to_string())
                .finish();
            let (status, res) = fixture::call(
                &engine,
                &format!(
                    "/api/torrents?searchId=offline&grouped=1&enrich=0&source=Knaben&{params}"
                ),
                None,
            )
            .await;
            assert_eq!(status, 200, "{res}");
            // Article removal can collide with another movie in the same year.
            // It must widen retrieval without promoting the ambiguous title.
            let uncertain = match i {
                10 => Some((examples[0], "shortened_title")),
                6 => Some((examples[7], "season_outside_known_range")),
                _ => None,
            };
            let expected_uncertain = match uncertain {
                Some((name, reason)) => {
                    res["uncertain"]["total"] == 1
                        && res["uncertain"]["items"][0]["title"] == name
                        && res["uncertain"]["items"][0]["uncertainty_reason"] == reason
                }
                None => res["uncertain"]["total"] == 0,
            };
            if res["recommended"]["items"][0]["title"] != examples[i]
                || res["recommended"]["total"] != 1
                || !expected_uncertain
            {
                failures.push((q, res));
            }
        }
        fixture::close(engine).await;
        assert!(failures.is_empty(), "{failures:?}");
    }
}
