use super::util::now_ms;
use crate::engine::shared;
use crate::engine::Shared;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::time::Duration;

pub async fn tmdb_get(
    engine: &Shared,
    path: &str,
    params: &Map<String, Value>,
    timeout_ms: u64,
) -> Option<Value> {
    crate::engine::tmdb::tmdb_get(engine, path, params, Duration::from_millis(timeout_ms)).await
}

pub async fn search_pick(pick_param: Option<&str>, query: &str, category: &str) -> Value {
    let supplied: Value = serde_json::from_str(pick_param.unwrap_or("null")).unwrap_or(Value::Null);
    let inferred = shared::call("stack-filter.pickMetaFromSearch", json!([query, category]))
        .await
        .unwrap_or(Value::Null);
    let media = supplied
        .get("mediaType")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !supplied.is_object() || !["movie", "tv"].contains(&media) {
        return inferred;
    }
    let title = crate::engine::search::util::js_slice(
        &sanitize_user_text(&super::util::js_string(
            supplied.get("title").filter(|v| !v.is_null()),
        )),
        200,
    );
    let year: String = super::util::str_or_empty(supplied.get("year"))
        .chars()
        .take(4)
        .collect();
    let id_text = super::util::js_string(supplied.get("id"));
    let id = if !id_text.is_empty() && id_text.chars().all(|c| c.is_ascii_digit()) {
        id_text
            .parse::<i64>()
            .map(Value::from)
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let mut pick = json!({ "title": title, "year": year, "mediaType": media, "id": id.as_i64().filter(|n|*n>0) });
    if media == "tv" && !pick["id"].is_null() && supplied["seasonCountTrusted"] != false {
        if let Some(count) = supplied["seasonCount"]
            .as_u64()
            .filter(|n| (1..=999).contains(n))
        {
            pick["seasonCount"] = json!(count);
        }
    }
    pick
}

pub fn sanitize_user_text(value: &str) -> String {
    value
        .chars()
        .filter(|c| (*c as u32) >= 32 && (*c as u32) != 127)
        .collect()
}

struct CacheEntry {
    until: i64,
    value: std::sync::Arc<tokio::sync::OnceCell<Value>>,
}

static IDENTITY_CACHE: Lazy<Mutex<indexmap::IndexMap<String, CacheEntry>>> =
    Lazy::new(|| Mutex::new(indexmap::IndexMap::new()));

pub(crate) fn reset() {
    IDENTITY_CACHE.lock().clear();
}

fn title_of(item: &Value) -> String {
    item.get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| item.get("name").and_then(Value::as_str))
        .unwrap_or("")
        .to_string()
}

fn year_of(item: &Value) -> String {
    let date = item
        .get("release_date")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| item.get("first_air_date").and_then(Value::as_str))
        .unwrap_or("");
    date.chars().take(4).collect()
}

struct Keys(HashMap<String, String>);

impl Keys {
    async fn of(&mut self, value: &str) -> String {
        if let Some(key) = self.0.get(value) {
            return key.clone();
        }
        let words = shared::call("stack-match.normalizeWords", json!([value]))
            .await
            .unwrap_or(Value::Null);
        let key: String = words
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        self.0.insert(value.to_string(), key.clone());
        key
    }
}

async fn same_title(keys: &mut Keys, item: &Value, title_key: &str) -> bool {
    for candidate in [
        Some(title_of(item)),
        item.get("original_title")
            .and_then(Value::as_str)
            .map(str::to_string),
        item.get("original_name")
            .and_then(Value::as_str)
            .map(str::to_string),
    ] {
        let text = candidate.unwrap_or_default();
        if keys.of(&text).await == title_key {
            return true;
        }
    }
    false
}

pub async fn resolve_title_identity(engine: &Shared, query: &str, pick: &Value) -> Value {
    let mut value = resolve(engine, query, pick, true).await;
    if value.is_object()
        && value["id"] == pick["id"]
        && value["mediaType"] == "tv"
        && value["seasonCount"].is_null()
        && !pick["seasonCount"].is_null()
    {
        value["seasonCount"] = pick["seasonCount"].clone();
    }
    value
}

pub async fn warm_title_identity(engine: &Shared, query: &str, pick: &Value) {
    crate::engine::breaker::warm_up(resolve(engine, query, pick, false)).await;
}

async fn resolve(engine: &Shared, query: &str, pick: &Value, keep_failure: bool) -> Value {
    let raw_title = pick
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| query.to_string());
    let title = crate::engine::search::util::js_slice(
        crate::re!(r"\s*\((?:19|20)[0-9]{2}\)\s*$")
            .replace(&raw_title, "")
            .trim(),
        200,
    );
    let year = match pick.get("year").filter(|v| super::util::truthy(v)) {
        Some(v) => super::util::js_string(Some(v)),
        None => crate::re!(r"\(([0-9]{4})\)\s*$")
            .captures(query)
            .map(|c| c[1].to_string())
            .unwrap_or_default(),
    };
    let media = pick
        .get("mediaType")
        .and_then(Value::as_str)
        .filter(|m| ["movie", "tv"].contains(m))
        .unwrap_or("")
        .to_string();
    let id_text = super::util::str_or_empty(pick.get("id"));
    let id: Option<i64> = if !id_text.is_empty() && id_text.chars().all(|c| c.is_ascii_digit()) {
        id_text.parse().ok()
    } else {
        None
    };

    let token = crate::engine::credentials::tmdb_read_token(engine);
    let key = serde_json::to_string(&json!([token, title, year, media, id])).unwrap_or_default();
    if super::library::translate::network_is_frozen() {
        let cache = IDENTITY_CACHE.lock();
        return cache
            .get(&key)
            .filter(|e| e.until > now_ms())
            .and_then(|e| e.value.get())
            .cloned()
            .unwrap_or(Value::Null);
    }
    let (cell, created) = {
        let mut cache = IDENTITY_CACHE.lock();
        match cache.get(&key) {
            Some(entry) if entry.until > now_ms() => (entry.value.clone(), false),
            _ => {
                let cell = std::sync::Arc::new(tokio::sync::OnceCell::new());
                cache.shift_remove(&key);
                cache.insert(
                    key.clone(),
                    CacheEntry {
                        until: now_ms() + 60_000,
                        value: cell.clone(),
                    },
                );
                if cache.len() > 300 {
                    cache.shift_remove_index(0);
                }
                (cell, true)
            }
        }
    };
    let task_engine = engine.clone();
    let task_token = token.clone();
    let key_for_ttl = key.clone();
    let identity = cell
        .get_or_init(|| async move {
            let identity =
                compute_identity(&task_engine, &title, &year, &media, id, &task_token).await;
            if !identity.is_null() {
                if let Some(entry) = IDENTITY_CACHE.lock().get_mut(&key_for_ttl) {
                    entry.until = now_ms() + 24 * 60 * 60 * 1000;
                }
            }
            identity
        })
        .await
        .clone();
    if crate::engine::credentials::tmdb_read_token(engine) != token {
        return Value::Null;
    }
    if identity.is_null() && created && !keep_failure {
        let mut cache = IDENTITY_CACHE.lock();
        if cache
            .get(&key)
            .is_some_and(|entry| std::sync::Arc::ptr_eq(&entry.value, &cell))
        {
            cache.shift_remove(&key);
        }
    }
    identity
}

async fn get(engine: &Shared, path: &str, params: Value) -> Option<Value> {
    tmdb_get(
        engine,
        path,
        params.as_object().unwrap_or(&Map::new()),
        2500,
    )
    .await
}

fn identity_detail_params(media: &str) -> Value {
    json!({ "append_to_response": if media == "movie" { "alternative_titles,translations,external_ids,credits" } else { "alternative_titles,translations,external_ids" } })
}

fn credit_names(detail: &Value) -> (Vec<String>, Vec<String>) {
    let credits = &detail["credits"];
    let crew = credits["crew"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["job"] == "Director")
        .take(4);
    let cast = credits["cast"].as_array().into_iter().flatten().take(8);
    let mut directors = Vec::new();
    let mut actors = Vec::new();
    for (people, names) in [
        (crew.collect::<Vec<_>>(), &mut directors),
        (cast.collect(), &mut actors),
    ] {
        for person in people {
            if let Some(name) = person["name"].as_str().map(str::trim).filter(|s| {
                !s.is_empty() && s.chars().count() <= 100 && !s.chars().any(char::is_control)
            }) {
                if !names.iter().any(|n| n == name) {
                    names.push(name.to_string());
                }
            }
        }
    }
    (directors, actors)
}

async fn compute_identity(
    engine: &Shared,
    title: &str,
    year: &str,
    media: &str,
    id: Option<i64>,
    token: &str,
) -> Value {
    if title.is_empty() {
        return Value::Null;
    }
    let mut keys = Keys(HashMap::new());
    let title_key = keys.of(title).await;
    let detail_params = identity_detail_params(media);
    let detail_future = async {
        match (id, media.is_empty()) {
            (Some(id), false) => {
                get(engine, &format!("/{media}/{id}"), detail_params.clone()).await
            }
            _ => None,
        }
    };
    let search_future = get(
        engine,
        "/search/multi",
        json!({ "query": title, "include_adult": false }),
    );
    let (early_detail, search) = tokio::join!(detail_future, search_future);
    // A bare final number can be part of a title ("Blade Runner 2049").
    // Prefer a full title match, then try an exact-year lookup for a typed remake.
    let typed_year = if id.is_none() && year.is_empty() {
        title.rsplit_once(' ').filter(|(name, y)| {
            !name.trim().is_empty()
                && y.len() == 4
                && y.bytes().all(|c| c.is_ascii_digit())
                && (y.starts_with("19") || y.starts_with("20"))
        })
    } else {
        None
    };
    let mut matches: Vec<Value> = Vec::new();
    for r in search
        .as_ref()
        .and_then(|s| s.get("results"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        if matches!(
            r.get("media_type").and_then(Value::as_str),
            Some("movie") | Some("tv")
        ) && same_title(&mut keys, &r, &title_key).await
        {
            matches.push(r);
        }
    }
    let mut choices: Vec<Value> = matches
        .iter()
        .filter(|r| {
            (media.is_empty() || r.get("media_type").and_then(Value::as_str) == Some(media))
                && (year.is_empty() || year_of(r) == year)
        })
        .cloned()
        .collect();
    async fn search_type(
        engine: &Shared,
        keys: &mut Keys,
        title: &str,
        title_key: &str,
        kind: &str,
        target_year: &str,
    ) -> Vec<Value> {
        let mut params = json!({ "query": title, "include_adult": false });
        if !target_year.is_empty() {
            params[if kind == "movie" {
                "primary_release_year"
            } else {
                "first_air_date_year"
            }] = json!(target_year);
        }
        let result = get(engine, &format!("/search/{kind}"), params).await;
        let mut out = Vec::new();
        for mut r in result
            .as_ref()
            .and_then(|s| s.get("results"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            r["media_type"] = json!(kind);
            if same_title(keys, &r, title_key).await {
                out.push(r);
            }
        }
        out
    }

    let (title, year, title_key) = if let Some((name, y)) = typed_year
        .filter(|_| matches.is_empty() && search.as_ref().is_some_and(|s| s["results"].is_array()))
    {
        let key = keys.of(name).await;
        for kind in ["movie", "tv"] {
            if media.is_empty() || media == kind {
                let found = search_type(engine, &mut keys, name, &key, kind, y).await;
                matches.extend(found.iter().cloned());
                choices.extend(found.into_iter().filter(|r| year_of(r) == y));
            }
        }
        (name, y, key)
    } else {
        (title, year, title_key)
    };
    if id.is_none()
        && typed_year.is_none()
        && choices.is_empty()
        && !media.is_empty()
        && !year.is_empty()
    {
        let found = search_type(engine, &mut keys, title, &title_key, media, year).await;
        matches.extend(found.iter().cloned());
        choices = found.into_iter().filter(|r| year_of(r) == year).collect();
    }
    let selected = match (id, media.is_empty()) {
        (Some(id), false) => json!({ "id": id, "media_type": media }),
        _ if choices.len() == 1 => choices[0].clone(),

        _ => return Value::Null,
    };
    let selected_media = selected
        .get("media_type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let detail = match early_detail {
        Some(d) => Some(d),
        None if id.is_some() && !media.is_empty() => None,
        None => {
            get(
                engine,
                &format!(
                    "/{selected_media}/{}",
                    super::util::js_string(selected.get("id"))
                ),
                identity_detail_params(&selected_media),
            )
            .await
        }
    };
    let Some(detail) = detail else {
        return Value::Null;
    };
    if detail["id"].as_i64().filter(|n| *n > 0).is_none() || detail["id"] != selected["id"] {
        return Value::Null;
    }
    if id.is_none() && !year.is_empty() && !year_of(&detail).is_empty() && year_of(&detail) != year
    {
        return Value::Null;
    }
    let season_count = if selected_media == "tv"
        && !token.is_empty()
        && crate::engine::credentials::tmdb_read_token(engine) == token
    {
        crate::engine::tmdb::identity_season_count(&selected, &detail)
    } else {
        None
    };

    let other = if selected_media == "tv" {
        "movie"
    } else {
        "tv"
    };
    if !media.is_empty()
        && !matches
            .iter()
            .any(|r| r.get("media_type").and_then(Value::as_str) == Some(other))
    {
        let detail_year = year_of(&detail);
        let y = if detail_year.is_empty() {
            year.to_string()
        } else {
            detail_year
        };
        matches.extend(search_type(engine, &mut keys, title, &title_key, other, &y).await);
    }
    let alt_titles: Vec<Value> = detail
        .get("alternative_titles")
        .and_then(|a| a.get("titles").or_else(|| a.get("results")))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let translations: Vec<Value> = detail
        .get("translations")
        .and_then(|t| t.get("translations"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let tr_title = |r: &Value| -> Option<String> {
        let data = r.get("data")?;
        data.get("title")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| data.get("name").and_then(Value::as_str))
            .map(str::to_string)
    };
    // Keep language and region attached to the selected detail id. Search ranking
    // alone cannot distinguish a movie from a series or a same-name remake.
    let localized = |language: &str, region: &str| {
        translations
            .iter()
            .filter(|r| r["iso_639_1"] == language)
            .filter_map(|r| tr_title(r).map(|s| (r["iso_3166_1"] != region, s)))
            .filter(|(_, s)| !s.trim().is_empty())
            .min_by_key(|(other, _)| *other)
            .map(|(_, s)| s)
    };
    let chinese = localized("zh", "CN").or_else(|| {
        alt_titles
            .iter()
            .find(|r| r["iso_3166_1"] == "CN")
            .and_then(|r| r["title"].as_str())
            .map(str::to_owned)
    });
    let english = localized("en", "US").or_else(|| {
        let text = title_of(&detail);
        text.chars()
            .any(|c| c.is_ascii_alphabetic())
            .then_some(text)
    });
    let mut aliases: Vec<String> = Vec::new();
    let mut push_alias = |value: Option<String>| {
        if let Some(v) = value {
            let t = v.trim().to_string();
            if !t.is_empty() && !aliases.contains(&t) {
                aliases.push(t);
            }
        }
    };
    push_alias(Some(title.to_string()));
    push_alias(chinese.clone());
    push_alias(english.clone());
    push_alias(Some(title_of(&detail)));
    push_alias(
        detail
            .get("original_title")
            .and_then(Value::as_str)
            .map(str::to_string),
    );
    push_alias(
        detail
            .get("original_name")
            .and_then(Value::as_str)
            .map(str::to_string),
    );
    for r in &alt_titles {
        push_alias(r.get("title").and_then(Value::as_str).map(str::to_string));
    }
    for r in &translations {
        push_alias(tr_title(r));
    }
    aliases.truncate(100);
    let mut search_aliases: Vec<String> = Vec::new();
    let mut push_search = |value: Option<String>| {
        if let Some(v) = value.filter(|v| !v.is_empty()) {
            if !search_aliases.contains(&v) {
                search_aliases.push(v);
            }
        }
    };
    push_search(Some(title_of(&detail)));
    push_search(
        detail
            .get("original_title")
            .and_then(Value::as_str)
            .map(str::to_string),
    );
    push_search(
        detail
            .get("original_name")
            .and_then(Value::as_str)
            .map(str::to_string),
    );
    for r in &alt_titles {
        if ["US", "GB", "AU", "CA", "NZ", "IE"]
            .contains(&r.get("iso_3166_1").and_then(Value::as_str).unwrap_or(""))
        {
            push_search(r.get("title").and_then(Value::as_str).map(str::to_string));
        }
    }
    for r in &translations {
        if r.get("iso_639_1").and_then(Value::as_str) == Some("en") {
            push_search(tr_title(r));
        }
    }
    let imdb = detail
        .get("imdb_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            detail
                .get("external_ids")
                .and_then(|e| e.get("imdb_id"))
                .and_then(Value::as_str)
        })
        .unwrap_or("");
    let imdb = if crate::re!(r"^tt[0-9]+$").is_match(imdb) {
        json!(imdb)
    } else {
        Value::Null
    };
    let countries = detail.get("origin_country").cloned().unwrap_or_else(|| {
        json!(detail
            .get("production_countries")
            .and_then(Value::as_array)
            .map(|a| a
                .iter()
                .map(|c| c.get("iso_3166_1").cloned().unwrap_or(Value::Null))
                .collect::<Vec<_>>())
            .unwrap_or_default())
    });
    let detail_title = title_of(&detail);
    let detail_year = year_of(&detail);
    let mut identity = json!({
        "title": if detail_title.is_empty() { title.to_string() } else { detail_title },
        "year": if detail_year.is_empty() { year.to_string() } else { detail_year },
        "mediaType": selected_media,
        "id": selected.get("id").cloned().unwrap_or(Value::Null),
        "aliases": aliases,
        "chineseTitle":chinese,
        "englishTitle":english,
        "imdbId": imdb,
        "searchAliases": search_aliases,
        "countries": countries,
    });
    if let Some(genres) = detail.get("genres").and_then(Value::as_array) {
        identity["isAnimation"] = json!(genres
            .iter()
            .any(|g| g.get("id").and_then(Value::as_i64) == Some(16)));
    }
    if selected_media == "movie" {
        let (directors, cast) = credit_names(&detail);
        identity["creditNames"] = json!(directors);
        identity["castNames"] = json!(cast);
    }
    if let Some(count) = season_count {
        identity["seasonCount"] = json!(count);
    }
    if let Some(seasons) = detail.get("seasons").and_then(Value::as_array) {
        identity["seasons"] = json!(seasons
            .iter()
            .take(60)
            .map(|s| {
                let number = super::util::number_or_zero(s.get("season_number"));
                json!({
                    "number": super::util::json_num(number),
                    "name": super::util::js_slice(&super::util::str_or_empty(s.get("name")), 100),
                    "year": super::util::str_or_empty(s.get("air_date")).chars().take(4).collect::<String>(),
                })
            })
            .collect::<Vec<_>>());
    }
    let selected_id = selected.get("id").cloned().unwrap_or(Value::Null);
    identity["otherWorks"] = json!(matches
        .iter()
        .filter(|r| r.get("id") != Some(&selected_id) || r.get("media_type").and_then(Value::as_str) != Some(selected_media.as_str()))
        .map(|r| json!({ "id": r.get("id").cloned().unwrap_or(Value::Null), "year": year_of(r), "mediaType": r.get("media_type").cloned().unwrap_or(Value::Null), "countries": r.get("origin_country").cloned().unwrap_or(json!([])) }))
        .collect::<Vec<_>>());
    identity
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{fixture, search::library::translate};
    #[tokio::test]
    async fn translation_belongs_to_selected_title_across_remakes_and_retries() {
        let engine = fixture::engine().await;
        engine.start();
        tokio::time::timeout(Duration::from_secs(3), engine.net.ready())
            .await
            .unwrap()
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        engine.config.set(
            "TMDB_READ_TOKEN",
            &format!("local-fixture-{}", rand::random::<u64>()),
        );
        engine
            .config
            .set("TBOT_TEST_TMDB_URL", &format!("http://{address}"));
        let app=axum::Router::new().fallback(|uri:http::Uri| async move {
            let old=json!({"title":"The Thing","media_type":"movie","id":10,"release_date":"1982-06-25"});
            let new=json!({"title":"The Thing","media_type":"movie","id":20,"release_date":"2011-10-14"});
            let mut reply=match uri.path() {
                "/search/multi"|"/search/movie"=>json!({"results":[new,old]}),
                "/movie/10"=>old,
                "/movie/20"=>new,
                "/movie/30"=>old,
                _=>json!({"results":[]}),
            };
            if reply.get("id").is_some(){
                reply["translations"]=json!({"translations":[
                    {"iso_639_1":"zh","iso_3166_1":"HK","data":{"title":"其他"}},
                    {"iso_639_1":"zh","iso_3166_1":"CN","data":{"title":if reply["id"]==10 {"怪形"} else {"怪形前传"}}}
                ]});
            }
            axum::Json(reply)
        });
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for (id, year, cn) in [(10, "1982", "怪形"), (20, "2011", "怪形前传")] {
            let pick = json!({"id":id,"mediaType":"movie","title":"The Thing","year":year});
            let result = resolve_title_identity(&engine, "The Thing", &pick).await;
            assert_eq!(
                translate::picked_translation(&result, false).as_deref(),
                Some(cn),
                "{result}"
            );
            let cached =
                translate::cache_only(resolve_title_identity(&engine, "The Thing", &pick)).await;
            assert_eq!(cached, result);
        }
        let wrong = json!({"id":30,"mediaType":"movie","title":"The Thing","year":"1982"});
        assert_eq!(
            resolve_title_identity(&engine, "The Thing", &wrong).await,
            Value::Null
        );
        for query in ["The Thing (1982)", "The Thing 1982"] {
            let result = resolve_title_identity(&engine, query, &Value::Null).await;
            assert_eq!(result["id"], 10, "{query}: {result}");
        }
        server.abort();
        fixture::close(engine).await;
    }
}
