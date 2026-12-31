use super::breaker;
use super::credentials;
use super::jsv::{self, or, string, string_or, truthy};
use super::shared;
use super::subtitles::{self, Episode};
use super::tmdb::{self, FetchError, Query};
use super::Shared;
use axum::extract::{RawQuery, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures::future::{BoxFuture, FutureExt, Shared as SharedFuture};
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub fn sanitize_user_text(value: Option<&str>) -> String {
    value
        .unwrap_or("")
        .chars()
        .filter(|c| (*c as u32) >= 32 && (*c as u32) != 127)
        .collect()
}

struct ValidityPatterns {
    software: Regex,
    version_year: Regex,
    version: Regex,
    patch: Regex,
    noise: Regex,
    cutoff: Regex,
    cutoff_partials: Regex,
    single_letter: Regex,
    numeric: Regex,
    spaces: Regex,
}

static VALIDITY: Lazy<ValidityPatterns> = Lazy::new(|| {
    ValidityPatterns {
    software: Regex::new(r"(?i)(?-u:\b)(adobe|microsoft|office|photoshop|autocad|keygen|skidrow|fitgirl|dodi|macapp|winapp|win64|win32|macos|activator|installer|pre-activated)(?-u:\b)").unwrap(),
    version_year: Regex::new(r"(?i)(?-u:\b)v20[0-9]{2}(?-u:\b)").unwrap(),
    version: Regex::new(r"(?i)(?-u:\b)v[0-9]+\.[0-9]+(\.[0-9]+)*(?-u:\b)").unwrap(),
    patch: Regex::new(r"(?i)(?-u:\b)patch$").unwrap(),
    noise: Regex::new(r"(?i)(?-u:\b)(dub|dubbed|mvo|avo|linefilm|tvshows|x264|x265|h264|h265|hevc|1080p|720p|2160p|4k|bluray|blu-ray|web-dl|webdl|webrip|hdrip|hdtv|dvdrip|diy|ttg|remux|bdrip|brrip|dd5\.1|eac3|dts|aac|gb|mb|tb)(?-u:\b)").unwrap(),
    cutoff: Regex::new(r"(?i)\s(bl|blu|web|webd|hd|hdt|x|x2|x26|10|108|72|720|21|216|dd|dd5|dt|dts|aa|aac|ch|chd|hf|hfr|re|rem|h2|h26|hev|hevc|av|avi|mk|mkv|mp|mp4)$").unwrap(),
    cutoff_partials: Regex::new(r"(?i)\s(the|a|an|and|of|in|to|for|with|at|by|from|is|on|or|with|as)$").unwrap(),
    single_letter: Regex::new(r"\s[a-zA-Z]$").unwrap(),
    numeric: Regex::new("^[0-9\\s\\-.:'\u{e2}\u{20ac}\u{2122}!]+$").unwrap(),
    spaces: Regex::new(r"\s+").unwrap(),
}
});

pub fn is_valid_suggestion(title: &str) -> bool {
    let t = jsv::trim(title);
    if jsv::len16(t) < 2 {
        return false;
    }
    let p = &*VALIDITY;

    if p.software.is_match(t) {
        return false;
    }

    if p.version_year.is_match(t) || p.version.is_match(t) {
        return false;
    }

    if p.patch.is_match(t) && p.spaces.split(t).count() > 3 {
        return false;
    }

    if p.noise.is_match(t) {
        return false;
    }

    if p.cutoff.is_match(t) {
        return false;
    }

    if p.cutoff_partials.is_match(t) {
        return false;
    }

    if p.single_letter.is_match(t) {
        return false;
    }

    if p.numeric.is_match(t) {
        return false;
    }

    if t.matches('(').count() != t.matches(')').count()
        || t.matches('[').count() != t.matches(']').count()
    {
        return false;
    }

    if jsv::len16(t) > 80 {
        return false;
    }
    let lower = t.to_lowercase();
    let words: Vec<&str> = p.spaces.split(&lower).filter(|w| !w.is_empty()).collect();
    if words.len() > 12 {
        return false;
    }
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for word in words {
        if jsv::len16(word) >= 4 {
            let count = seen.entry(word).or_default();
            *count += 1;
            if *count >= 2 {
                return false;
            }
        }
    }
    true
}

static MATCH_PUNCTUATION: Lazy<Regex> = Lazy::new(|| {
    Regex::new("[:()\\[\\]{}.,_\\-\u{2013}\u{2014}\u{2018}\u{2019}\u{201c}\u{201d}!?'\"/]").unwrap()
});
static SPACES: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());
static TRAILING_YEAR: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s*\([0-9]{4}\)\s*$").unwrap());

fn norm_for_match(text: &str) -> String {
    use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

    let lower: String = text
        .to_lowercase()
        .nfkd()
        .filter(|c| !is_combining_mark(*c))
        .nfc()
        .collect();
    let spaced = MATCH_PUNCTUATION.replace_all(&lower, " ");
    jsv::trim(&SPACES.replace_all(&spaced, " ")).to_string()
}

#[derive(Clone)]
struct Meta {
    title: String,
    pop: f64,
    year: Value,
    backdrop: Value,
    poster: Value,
    kind: Value,
    id: Value,
}

fn first_truthy(a: &Value, b: &Value) -> Value {
    if truthy(Some(a)) {
        a.clone()
    } else if truthy(Some(b)) {
        b.clone()
    } else {
        Value::Null
    }
}

#[allow(clippy::too_many_arguments)]
fn add_suggestion(
    map: &mut IndexMap<String, Meta>,
    title: &str,
    popularity: f64,
    year: Value,
    backdrop: Value,
    poster: Value,
    kind: &str,
    id: &Value,
) {
    if title.is_empty() {
        return;
    }
    let clean = jsv::trim(title).to_string();

    let identified = truthy(Some(id)) && ["Movies", "TV Shows"].contains(&kind);
    if !identified && !is_valid_suggestion(&clean) {
        return;
    }
    let key = format!("{kind}:{}:{clean}", string(Some(id)));
    let kind = Value::String(kind.to_string());
    match map.get_mut(&key) {
        Some(existing)
            if popularity.partial_cmp(&existing.pop) != Some(std::cmp::Ordering::Greater) =>
        {
            if !truthy(Some(&existing.year)) && truthy(Some(&year)) {
                existing.year = year;
            }
            if !truthy(Some(&existing.backdrop)) && truthy(Some(&backdrop)) {
                existing.backdrop = backdrop;
            }
            if !truthy(Some(&existing.poster)) && truthy(Some(&poster)) {
                existing.poster = poster;
            }
            if !truthy(Some(&existing.kind)) {
                existing.kind = kind;
            }
            if !truthy(Some(&existing.id)) && truthy(Some(id)) {
                existing.id = id.clone();
            }
        }
        existing => {
            let old = existing.cloned();
            let pick =
                |new: Value, old: Option<&Value>| first_truthy(&new, old.unwrap_or(&Value::Null));
            let meta = Meta {
                title: clean,
                pop: popularity,
                year: pick(year, old.as_ref().map(|m| &m.year)),
                backdrop: pick(backdrop, old.as_ref().map(|m| &m.backdrop)),
                poster: pick(poster, old.as_ref().map(|m| &m.poster)),
                kind: pick(kind, old.as_ref().map(|m| &m.kind)),
                id: pick(id.clone(), old.as_ref().map(|m| &m.id)),
            };
            map.insert(key, meta);
        }
    }
}

struct TrendingCache {
    token: String,
    at: Instant,
    list: Value,
}

const TRENDING_TTL: Duration = Duration::from_secs(10 * 60);

const QUERY_TTL: Duration = Duration::from_secs(5 * 60);
const QUERY_CACHE_LIMIT: usize = 64;
type SuggestionKey = (String, String);
type SuggestionLookup = SharedFuture<BoxFuture<'static, SuggestionResult>>;
#[derive(Clone)]
struct SuggestionResult {
    list: Value,
    degraded: bool,
    reason: String,
}
impl SuggestionResult {
    fn unavailable(reason: &str) -> Self {
        Self {
            list: json!([]),
            degraded: true,
            reason: reason.into(),
        }
    }
}

fn query_key(token: &str, q: &str) -> SuggestionKey {
    (
        token.to_string(),
        q.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase(),
    )
}
#[derive(Default)]
struct SuggestionsState {
    trending: Mutex<Option<TrendingCache>>,
    queries: Mutex<IndexMap<SuggestionKey, (Instant, Value)>>,
    pending: Mutex<HashMap<SuggestionKey, SuggestionLookup>>,
}

struct PendingSuggestion {
    state: Arc<SuggestionsState>,
    key: SuggestionKey,
}
impl Drop for PendingSuggestion {
    fn drop(&mut self) {
        self.state.pending.lock().remove(&self.key);
    }
}

impl SuggestionsState {
    fn cached_query(&self, token: &str, q: &str) -> Option<Value> {
        let mut cache = self.queries.lock();
        let key = query_key(token, q);
        match cache.get(&key) {
            Some((at, list)) if at.elapsed() < QUERY_TTL => Some(list.clone()),
            Some(_) => {
                cache.shift_remove(&key);
                None
            }
            None => None,
        }
    }

    fn store_query(&self, token: String, q: String, list: Value) {
        let mut cache = self.queries.lock();
        let key = query_key(&token, &q);
        cache.shift_remove(&key);
        cache.insert(key, (Instant::now(), list));
        while cache.len() > QUERY_CACHE_LIMIT {
            cache.shift_remove_index(0);
        }
    }

    fn cached_trending(&self, token: &str) -> Option<Value> {
        let cache = self.trending.lock();
        let cache = cache.as_ref()?;
        (cache.token == token && cache.at.elapsed() < TRENDING_TTL).then(|| cache.list.clone())
    }

    fn complete(
        &self,
        token: &str,
        current_token: &str,
        q: &str,
        trending: bool,
        result: SuggestionResult,
    ) -> SuggestionResult {
        if current_token != token {
            return SuggestionResult::unavailable("credentials-changed");
        }
        if result.degraded {
            if trending {
                *self.trending.lock() = None;
            }
        } else if trending {
            *self.trending.lock() = Some(TrendingCache {
                token: token.into(),
                at: Instant::now(),
                list: result.list.clone(),
            });
        } else {
            self.store_query(token.into(), q.into(), result.list.clone());
        }
        result
    }

    async fn resolve(
        self: &Arc<Self>,
        token: String,
        q: String,
        trending: bool,
        work: BoxFuture<'static, SuggestionResult>,
    ) -> SuggestionResult {
        let key = query_key(&token, if trending { "" } else { &q });
        let shared = {
            let mut pending = self.pending.lock();

            let cached = if trending {
                self.cached_trending(&token)
            } else {
                self.cached_query(&token, &q)
            };
            let cached = cached.map(|list| SuggestionResult {
                list,
                degraded: false,
                reason: String::new(),
            });
            if let Some(result) = cached {
                return result;
            }
            if let Some(existing) = pending.get(&key) {
                existing.clone()
            } else {
                let owner = PendingSuggestion {
                    state: self.clone(),
                    key: key.clone(),
                };

                let handle = tokio::spawn(async move {
                    let _owner = owner;
                    work.await
                });
                let shared = async move {
                    handle
                        .await
                        .unwrap_or_else(|_| SuggestionResult::unavailable("request-stopped"))
                }
                .boxed()
                .shared();
                pending.insert(key, shared.clone());
                shared
            }
        };
        shared.await
    }
}

fn suggestions_state(engine: &Shared) -> Arc<SuggestionsState> {
    engine.ext(SuggestionsState::default)
}

fn with_headers(list: Value, degraded: bool, reason: &str, envelope: bool) -> Response {
    let body = if envelope {
        json!({ "results": list, "degraded": degraded, "reason": reason })
    } else {
        list
    };
    let mut response = Json(body).into_response();
    let headers = response.headers_mut();
    headers.insert(
        "X-Suggestions-Degraded",
        http::HeaderValue::from_static(if degraded { "1" } else { "0" }),
    );
    if let Ok(value) = http::HeaderValue::from_str(reason) {
        if !reason.is_empty() {
            headers.insert("X-Suggestions-Reason", value);
        }
    }
    headers.insert(
        "Access-Control-Expose-Headers",
        http::HeaderValue::from_static("X-Suggestions-Degraded, X-Suggestions-Reason"),
    );
    response
}

fn build_list(results: &[Value], query: &str, want_trending: bool, today: &str) -> Value {
    let mut map: IndexMap<String, Meta> = IndexMap::new();
    for item in results {
        let media = item.get("media_type").and_then(Value::as_str).unwrap_or("");
        if media != "movie" && media != "tv" {
            continue;
        }
        let popularity = {
            let p = item.get("popularity");
            if truthy(p) {
                jsv::number(p)
            } else {
                0.0
            }
        };

        if popularity < 0.5 && !truthy(item.get("poster_path")) {
            continue;
        }

        let date = string_or(&[item.get("release_date"), item.get("first_air_date")]);
        if date.is_empty() || date.as_str() > today {
            continue;
        }
        let zh = or(&[item.get("title"), item.get("name")]);
        let en = or(&[item.get("original_title"), item.get("original_name")]);
        let year = {
            let y = jsv::slice16(&date, 4);
            if y.is_empty() {
                Value::Null
            } else {
                Value::String(y)
            }
        };
        let backdrop = item
            .get("backdrop_path")
            .filter(|v| truthy(Some(v)))
            .cloned()
            .unwrap_or(Value::Null);
        let poster = item
            .get("poster_path")
            .filter(|v| truthy(Some(v)))
            .cloned()
            .unwrap_or(Value::Null);
        let kind = if media == "tv" { "TV Shows" } else { "Movies" };
        let id = item.get("id").cloned().unwrap_or(Value::Null);
        for name in [zh, en] {
            if truthy(name) {
                add_suggestion(
                    &mut map,
                    &string(name),
                    popularity,
                    year.clone(),
                    backdrop.clone(),
                    poster.clone(),
                    kind,
                    &id,
                );
            }
        }
    }
    let tokens: Vec<String> = if want_trending {
        Vec::new()
    } else {
        norm_for_match(query)
            .split(' ')
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .collect()
    };
    let mut list: Vec<Meta> = map
        .into_values()
        .filter(|meta| {
            if tokens.is_empty() {
                return true;
            }
            let normalized = norm_for_match(&meta.title);
            tokens
                .iter()
                .all(|token| normalized.contains(token.as_str()))
        })
        .collect();

    list.sort_by(|a, b| {
        b.pop
            .partial_cmp(&a.pop)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut seen = std::collections::HashSet::new();
    let out: Vec<Value> = list
        .into_iter()
        .filter(|meta| {
            seen.insert(format!(
                "{}:{}:{}",
                string(Some(&meta.kind)),
                string(Some(&meta.id)),
                norm_for_match(&meta.title)
            ))
        })
        .map(|meta| {
            let art = |value: &Value, size: &str| {
                if truthy(Some(value)) {
                    json!(format!(
                        "https://image.tmdb.org/t/p/{size}{}",
                        string(Some(value))
                    ))
                } else {
                    Value::Null
                }
            };
            json!({
                "title": meta.title,
                "popularity": jsv::num(if meta.pop.is_nan() { 0.0 } else { meta.pop }),
                "year": if truthy(Some(&meta.year)) { meta.year.clone() } else { Value::Null },
                "type": if truthy(Some(&meta.kind)) { meta.kind.clone() } else { Value::Null },
                "id": if truthy(Some(&meta.id)) { meta.id.clone() } else { Value::Null },

                "thumb": art(&meta.backdrop, "w300"),
                "poster": art(&meta.poster, "w185"),
            })
        })
        .collect();
    Value::Array(out)
}

struct SuggestionRequest {
    query: String,
    trending: bool,
    envelope: bool,
}

fn suggestion_request(raw: Option<&str>) -> SuggestionRequest {
    let query = Query::parse(raw);
    let q = sanitize_user_text(query.get("q").as_deref());
    let q = jsv::trim(&q).to_string();
    let q = jsv::trim(&TRAILING_YEAR.replace(&q, "")).to_string();
    let trending = q.is_empty();
    SuggestionRequest {
        query: q,
        trending,
        envelope: query.get("envelope").as_deref() == Some("1"),
    }
}

async fn suggest_with_year<F, Fut>(q: &str, mut lookup: F) -> SuggestionResult
where
    F: FnMut(&str) -> Fut,
    Fut: std::future::Future<Output = SuggestionResult>,
{
    let literal = lookup(q).await;
    if literal.degraded || !literal.list.as_array().is_some_and(Vec::is_empty) {
        return literal;
    }
    let Some((title, year)) = q.rsplit_once(char::is_whitespace) else {
        return literal;
    };
    let title = title.trim_end();
    if year.len() != 4
        || !year
            .parse::<u16>()
            .is_ok_and(|y| (1800..=2099).contains(&y))
        || jsv::len16(title) < 2
    {
        return literal;
    }
    let mut dated = lookup(title).await;
    if let Some(rows) = dated.list.as_array_mut() {
        rows.retain(|row| row["year"].as_str() == Some(year));
    }
    dated
}

async fn suggestions(State(engine): State<Shared>, RawQuery(raw): RawQuery) -> Response {
    let SuggestionRequest {
        query: q,
        trending: want_trending,
        envelope,
    } = suggestion_request(raw.as_deref());
    let token = credentials::tmdb_read_token(&engine);
    let state = suggestions_state(&engine);
    let result = suggest_with_year(&q, |text| {
        let work = fetch_suggestions(
            engine.clone(),
            state.clone(),
            token.clone(),
            text.into(),
            want_trending,
        )
        .boxed();
        state.resolve(token.clone(), text.into(), want_trending, work)
    })
    .await;
    if credentials::tmdb_read_token(&engine) != token {
        return with_headers(json!([]), true, "credentials-changed", envelope);
    }
    with_headers(result.list, result.degraded, &result.reason, envelope)
}

async fn fetch_suggestions(
    engine: Shared,
    state: Arc<SuggestionsState>,
    token: String,
    q: String,
    want_trending: bool,
) -> SuggestionResult {
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let mut degraded = false;
    let mut reason = String::new();
    let mut results: Vec<Value> = Vec::new();
    if token.is_empty() {
        degraded = true;
        reason = "not-configured".into();
    } else {
        let mut params = Map::new();
        let endpoint = if want_trending {
            params.insert("language".into(), json!("en-US"));
            "/trending/all/week"
        } else {
            let cjk = shared::call("search-query.hasCjkChars", json!([q]))
                .await
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            params.insert("query".into(), json!(q));
            params.insert(
                "language".into(),
                json!(if cjk { "zh-CN" } else { "en-US" }),
            );
            params.insert("include_adult".into(), json!("true"));
            "/search/multi"
        };
        if credentials::tmdb_read_token(&engine) != token {
            return SuggestionResult::unavailable("credentials-changed");
        }
        match tmdb::fetch(
            &engine,
            breaker::Scope::Suggestions,
            endpoint,
            &params,
            &token,
            Duration::from_secs(6),
        )
        .await
        {
            Ok(data) => match data.get("results").and_then(Value::as_array) {
                Some(items) => results = items.clone(),
                None => {
                    degraded = true;
                    reason = "invalid-response".into();
                }
            },
            Err(error) => {
                degraded = true;
                match &error {
                    FetchError::Status(401) | FetchError::Status(403) => {
                        reason = "unauthorized".into();
                    }
                    FetchError::RateLimited(_) | FetchError::Status(429) => {
                        reason = "rate-limited".into();
                    }

                    _ => {}
                }
                crate::log::log(format!(
                    "[Suggestions] TMDb {} failed: {error:?}",
                    if want_trending {
                        "trending/all/week"
                    } else {
                        "search/multi"
                    }
                ));
            }
        }
    }
    if credentials::tmdb_read_token(&engine) != token {
        return SuggestionResult::unavailable("credentials-changed");
    }
    let list = build_list(&results, &q, want_trending, &today);

    state.complete(
        &token,
        &credentials::tmdb_read_token(&engine),
        &q,
        want_trending,
        SuggestionResult {
            list,
            degraded,
            reason,
        },
    )
}

pub type GetFn =
    Arc<dyn Fn(String, Map<String, Value>) -> BoxFuture<'static, Option<Value>> + Send + Sync>;
pub type EpisodesFn = BoxFuture<'static, Option<Vec<Episode>>>;
const MAX_SAME_NAMED: usize = 5;
type Lookup = SharedFuture<BoxFuture<'static, PosterAnswer>>;

#[derive(Clone)]
struct PosterAnswer {
    value: Value,
    retryable: bool,
}

impl PosterAnswer {
    fn unavailable() -> Self {
        Self {
            value: Value::Null,
            retryable: true,
        }
    }
    fn missing() -> Self {
        Self {
            value: Value::Null,
            retryable: false,
        }
    }
}

struct PosterEntry {
    until: Arc<Mutex<Instant>>,
    lookup: Lookup,
}

pub struct PosterResolver {
    get: GetFn,
    cache: Mutex<IndexMap<String, PosterEntry>>,
}

static NON_ALNUM: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^\p{L}\p{N}]").unwrap());
static CJK: Lazy<Regex> = Lazy::new(|| Regex::new("[\u{3400}-\u{9fff}]").unwrap());
static POSTER_PATH: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^/[a-zA-Z0-9_-]+\.(?:jpg|jpeg|png|webp)$").unwrap());

pub fn poster_normalize(value: &str) -> String {
    let nfkc = icu_normalizer::ComposingNormalizerBorrowed::new_nfkc().normalize(value);
    let lower = nfkc.to_lowercase().replace('&', " and ");
    NON_ALNUM.replace_all(&lower, "").into_owned()
}

fn names(item: &Value) -> Vec<String> {
    ["title", "name", "original_title", "original_name"]
        .iter()
        .filter_map(|k| {
            item.get(*k)
                .filter(|v| truthy(Some(v)))
                .map(|v| string(Some(v)))
        })
        .collect()
}

fn item_year(item: &Value) -> String {
    jsv::slice16(
        &string_or(&[item.get("release_date"), item.get("first_air_date")]),
        4,
    )
}

impl PosterResolver {
    pub fn new(get: GetFn) -> Arc<Self> {
        Arc::new(PosterResolver {
            get,
            cache: Mutex::new(IndexMap::new()),
        })
    }

    async fn resolve_saved_answer(
        self: &Arc<Self>,
        name: &str,
        folder: Option<(String, EpisodesFn)>,
        saved: Option<subtitles::Identity>,
    ) -> PosterAnswer {
        let input = if let Some(saved) = saved {
            json!({"savedType": saved.media_type, "savedId": saved.tmdb_id})
        } else {
            let Ok(input) = shared::call("cloud-posters.releaseQueries", json!([name])).await
            else {
                return PosterAnswer::unavailable();
            };
            input
        };
        let (key, episodes) = match folder {
            Some((id, episodes)) => (format!("{input}\0{id}"), Some(episodes)),
            None => (input.to_string(), None),
        };

        let pending = {
            let mut cache = self.cache.lock();
            let fresh = cache
                .get(&key)
                .filter(|hit| *hit.until.lock() > Instant::now())
                .map(|hit| hit.lookup.clone());
            match fresh {
                Some(hit) => hit,
                None => {
                    let until = Arc::new(Mutex::new(Instant::now() + Duration::from_secs(60)));
                    let get = self.get.clone();
                    let entry_until = until.clone();
                    let handle =
                        tokio::spawn(
                            async move { lookup(get, input, entry_until, episodes).await },
                        );
                    let future: BoxFuture<'static, PosterAnswer> =
                        async move { handle.await.unwrap_or_else(|_| PosterAnswer::unavailable()) }
                            .boxed();
                    let shared = future.shared();
                    cache.insert(
                        key,
                        PosterEntry {
                            until,
                            lookup: shared.clone(),
                        },
                    );
                    while cache.len() > 500 {
                        cache.shift_remove_index(0);
                    }
                    shared
                }
            }
        };
        pending.await
    }
}

fn detail_params() -> Map<String, Value> {
    let mut params = Map::new();
    params.insert("language".into(), json!("en-US"));
    params.insert("include_image_language".into(), json!("en"));
    params.insert(
        "append_to_response".into(),
        json!("images,alternative_titles,translations"),
    );
    params
}

async fn lookup(
    get: GetFn,
    input: Value,
    until: Arc<Mutex<Instant>>,
    mut episodes: Option<EpisodesFn>,
) -> PosterAnswer {
    if let (Some(kind @ ("movie" | "tv")), Some(id @ 1..=9_999_999_999)) =
        (input["savedType"].as_str(), input["savedId"].as_u64())
    {
        let Some(detail) = get(format!("/{kind}/{id}"), detail_params())
            .await
            .filter(Value::is_object)
        else {
            return PosterAnswer::unavailable();
        };
        if detail["id"].as_u64() != Some(id) {
            return PosterAnswer::unavailable();
        }
        let Some(poster) = english_poster(&detail) else {
            return PosterAnswer::missing();
        };
        *until.lock() = Instant::now() + Duration::from_secs(24 * 60 * 60);
        return PosterAnswer {
            value: json!({"posterPath":poster["file_path"], "title":string_or(&[detail.get("title"),detail.get("name")]), "year":item_year(&detail), "mediaType":kind, "id":id}),
            retryable: false,
        };
    }
    let list = |key: &str| -> Vec<String> {
        input
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    };
    let queries = list("queries");
    let year_hints = list("yearHints");
    let title_parts = list("titleParts");
    let combined = input
        .get("combinedTitle")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let tv = input.get("tv").and_then(Value::as_bool).unwrap_or(false);
    let mut details: HashMap<String, Option<Value>> = HashMap::new();
    let mut unavailable = false;
    let mut folder: Option<Option<Vec<Episode>>> = None;
    for query in &queries {
        let mut params = Map::new();
        params.insert("query".into(), json!(query));
        params.insert("include_adult".into(), json!(false));
        params.insert(
            "language".into(),
            json!(if CJK.is_match(query) {
                "zh-CN"
            } else {
                "en-US"
            }),
        );
        let Some(result) = get(
            if tv { "/search/tv" } else { "/search/multi" }.into(),
            params,
        )
        .await
        else {
            return PosterAnswer::unavailable();
        };
        let parts: Vec<String> = std::iter::once(query.clone())
            .chain(title_parts.iter().cloned())
            .map(|p| poster_normalize(&p))
            .collect();
        let Some(results) = result.get("results").and_then(Value::as_array) else {
            return PosterAnswer::unavailable();
        };
        let kind_of = |item: &Value| {
            if tv {
                "tv".to_string()
            } else {
                item.get("media_type")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            }
        };
        let matches: Vec<&Value> = results
            .iter()
            .filter(|item| {
                let kind = kind_of(item);
                (kind == "tv" || kind == "movie")
                    && names(item)
                        .iter()
                        .any(|t| parts.contains(&poster_normalize(t)))
            })
            .collect();

        let dated: Vec<&Value> = if year_hints.is_empty() {
            matches.clone()
        } else {
            matches
                .iter()
                .copied()
                .filter(|item| year_hints.contains(&item_year(item)))
                .collect()
        };

        let mut choices = if !dated.is_empty() {
            dated
        } else if tv {
            matches
        } else {
            Vec::new()
        };

        if choices.is_empty() && !tv && !year_hints.is_empty() {
            choices = results
                .iter()
                .filter(|item| {
                    item.get("media_type").and_then(Value::as_str) == Some("movie")
                        && names(item)
                            .iter()
                            .any(|t| parts.contains(&poster_normalize(t)))
                        && item_year(item).parse::<u32>().ok().is_some_and(|year| {
                            year_hints.iter().any(|hint| {
                                hint.parse::<u32>()
                                    .ok()
                                    .is_some_and(|hint| year.abs_diff(hint) <= 1)
                            })
                        })
                })
                .collect();
        }

        if tv && (2..=MAX_SAME_NAMED).contains(&choices.len()) {
            if let Some(pending) = episodes.take() {
                folder = Some(pending.await);
            }
            match &folder {
                Some(None) => {
                    unavailable = true;
                    continue;
                }
                Some(Some(found)) if !found.is_empty() => {
                    let keys: Vec<String> = choices
                        .iter()
                        .map(|item| format!("tv/{}", string(item.get("id"))))
                        .collect();
                    let missing: Vec<&String> = keys
                        .iter()
                        .filter(|key| !details.contains_key(*key))
                        .collect();
                    let fetched = futures::future::join_all(
                        missing
                            .iter()
                            .map(|key| get(format!("/{key}"), detail_params())),
                    )
                    .await;
                    for (key, detail) in missing.into_iter().zip(fetched) {
                        details.insert(key.clone(), detail);
                    }
                    let read: Vec<Option<Value>> = keys
                        .iter()
                        .map(|key| details.get(key).cloned().flatten().filter(Value::is_object))
                        .collect();

                    if read.iter().any(Option::is_none) {
                        unavailable = true;
                        continue;
                    }
                    choices = choices
                        .into_iter()
                        .zip(read.iter().flatten())
                        .filter(|(_, detail)| subtitles::episodes_fit(detail, found))
                        .map(|(item, _)| item)
                        .collect();
                }
                _ => {}
            }
        }
        if choices.len() != 1 {
            continue;
        }
        let item = choices[0];
        let kind = kind_of(item);
        let detail_key = format!("{kind}/{}", string(item.get("id")));
        if !details.contains_key(&detail_key) {
            let detail = get(format!("/{detail_key}"), detail_params()).await;
            details.insert(detail_key.clone(), detail);
        }
        let Some(detail) = details
            .get(&detail_key)
            .cloned()
            .flatten()
            .filter(Value::is_object)
        else {
            unavailable = true;
            continue;
        };
        let item_names = names(item);
        if !title_parts.is_empty()
            && !item_names
                .iter()
                .any(|n| poster_normalize(n) == poster_normalize(&combined))
        {
            let alternative = detail.get("alternative_titles");
            let alt_list = or(&[
                alternative.and_then(|a| a.get("titles")),
                alternative.and_then(|a| a.get("results")),
            ]);
            let mut aliases: Vec<String> = item_names.clone();
            for value in alt_list.and_then(Value::as_array).into_iter().flatten() {
                if truthy(value.get("title")) {
                    aliases.push(string(value.get("title")));
                }
            }
            for value in detail
                .get("translations")
                .and_then(|t| t.get("translations"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let data = value.get("data");
                if let Some(title) = or(&[
                    data.and_then(|d| d.get("title")),
                    data.and_then(|d| d.get("name")),
                ])
                .filter(|v| truthy(Some(v)))
                {
                    aliases.push(string(Some(title)));
                }
            }
            let aliases: Vec<String> = aliases.iter().map(|a| poster_normalize(a)).collect();
            if !title_parts
                .iter()
                .all(|part| aliases.contains(&poster_normalize(part)))
            {
                continue;
            }
        }

        let poster = english_poster(&detail);
        let Some(poster) = poster else { continue };
        *until.lock() = Instant::now() + Duration::from_secs(24 * 60 * 60);
        return PosterAnswer {
            value: json!({
                "posterPath": poster["file_path"],
                "title": string_or(&[detail.get("title"), detail.get("name")]),
                "year": item_year(item),
                "mediaType": kind,
                "id": item.get("id").cloned().unwrap_or(Value::Null),
            }),
            retryable: false,
        };
    }
    if unavailable {
        PosterAnswer::unavailable()
    } else {
        PosterAnswer::missing()
    }
}

fn english_poster(detail: &Value) -> Option<&Value> {
    detail
        .get("images")
        .and_then(|images| images.get("posters"))
        .and_then(Value::as_array)?
        .iter()
        .find(|image| {
            image.get("iso_639_1").and_then(Value::as_str) == Some("en")
                && POSTER_PATH.is_match(&string_or(&[image.get("file_path")]))
        })
}

#[derive(Default)]
struct Posters(Mutex<Option<(String, Arc<PosterResolver>)>>);

fn resolver(engine: &Shared) -> Arc<PosterResolver> {
    let posters = engine.ext(Posters::default);
    let mut current = posters.0.lock();
    let token = credentials::tmdb_read_token(engine);
    if let Some((_, resolver)) = current.as_ref().filter(|(owner, _)| owner == &token) {
        return resolver.clone();
    }
    let request_engine = engine.clone();
    let request_token = token.clone();
    let get: GetFn = Arc::new(move |endpoint, params| {
        let (engine, token) = (request_engine.clone(), request_token.clone());
        async move {
            tmdb::fetch(
                &engine,
                breaker::Scope::Suggestions,
                &endpoint,
                &tmdb::with_language(&params),
                &token,
                Duration::from_secs(4),
            )
            .await
            .ok()
        }
        .boxed()
    });
    let resolver = PosterResolver::new(get);
    *current = Some((token, resolver.clone()));
    resolver
}

fn valid_download_hash(hash: &str) -> bool {
    (hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        || (hash
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("ed2k:"))
            && hash
                .get(5..)
                .is_some_and(|hex| hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit())))
}

async fn cloud_poster(State(engine): State<Shared>, RawQuery(raw): RawQuery) -> Response {
    let query = Query::parse(raw.as_deref());
    let session = query.single("cloudSession").unwrap_or_default();
    let changed = || {
        super::json_error(
            http::StatusCode::CONFLICT,
            "Cloud changed. Refresh the file listing.",
        )
    };
    if query.single("cloud").as_deref() == Some("guangya") {
        let service = super::guangya::guangya(&engine);
        let Some(owner) = service.poster_owner(&session) else {
            return changed();
        };
        let response = lookup_poster(&engine, query, Some(&owner)).await;
        if service.poster_owner(&session).as_deref() != Some(owner.as_str()) {
            return changed();
        }
        return response;
    }
    let cloud = super::cloud::cloud(&engine);
    let current =
        || session.is_empty() || cloud.current_session().as_deref() == Some(session.as_str());
    if !current() {
        return changed();
    }
    let response = lookup_poster(&engine, query, None).await;
    if !current() {
        return changed();
    }
    response
}
async fn lookup_poster(engine: &Shared, query: Query, owner: Option<&str>) -> Response {
    let observed_name = query.single("name").unwrap_or_default();
    let name = query
        .single("name")
        .map(|n| jsv::slice16(jsv::trim(&n), 500))
        .unwrap_or_default();
    if name.is_empty() {
        return super::json_error(
            http::StatusCode::BAD_REQUEST,
            "A saved filename is required.",
        );
    }

    if let Some(owner) = owner {
        let hash = query
            .single("hash")
            .filter(|hash| valid_download_hash(hash));
        return guangya_poster(
            engine,
            owner,
            query.single("item"),
            &name,
            hash,
            query.single("cached").as_deref() == Some("1"),
        )
        .await;
    }

    let folder_id = query
        .single("folder")
        .filter(|id| (1..=19).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()));
    let item_id = query
        .single("item")
        .or_else(|| folder_id.clone())
        .filter(|id| (1..=19).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()));

    let download_hash = query
        .single("hash")
        .filter(|hash| valid_download_hash(hash));
    let persistence = if let Some(item) = item_id {
        let cloud = super::cloud::cloud(engine);
        match cloud.read_latest(&super::cloud::Ctx::default()).await {
            Ok(auth) if auth.ok() => {
                let cache = super::cloud_posters::cache(engine);
                match subtitles::account(&auth) {
                    Ok(owner) => cache
                        .lease(&owner, &item, &observed_name)
                        .await
                        .ok()
                        .flatten()
                        .map(|lease| (cache, lease, auth.session)),
                    Err(_) => None,
                }
            }
            _ => None,
        }
    } else {
        None
    };
    let cached_only = query.single("cached").as_deref() == Some("1");
    let mut prefetched_chosen: Option<Option<super::cloud_posters::Chosen>> = None;
    let mut prefetched_downloading: Option<Option<(super::cloud_posters::Chosen, String)>> = None;
    if let Some((cache, lease, session)) = &persistence {
        if let Ok(Some(hit)) = cache.hit(lease).await {
            let mut use_hit = true;

            if !cached_only {
                if let Some(hash) = &download_hash {
                    let bound = cache.chosen(lease).await.ok().flatten();
                    if bound.is_none() {
                        match saved_download(engine, hash).await {
                            Ok(found) => {
                                if let Some((saved_choice, _)) = &found {
                                    let expected = super::cloud_posters::artwork_key(&json!({
                                        "mediaType": saved_choice.identity.media_type,
                                        "id": saved_choice.identity.tmdb_id,
                                    }));
                                    if expected.is_some()
                                        && hit["cloudPosterKey"].as_str() != expected.as_deref()
                                    {
                                        use_hit = false;
                                    }
                                }
                                prefetched_downloading = Some(found);
                            }
                            Err(()) => {
                                return Json(json!({"posterPath":null,"retryable":true}))
                                    .into_response()
                            }
                        }
                    }
                    prefetched_chosen = Some(bound);
                }
            }
            if use_hit {
                if super::cloud::cloud(engine).current_session().as_ref() == Some(session) {
                    return Json(hit).into_response();
                }
                return Json(json!({"posterPath":null,"retryable":true})).into_response();
            }
        }
    }

    if cached_only {
        return Json(json!({"posterPath":null,"retryable":true,"notSaved":true})).into_response();
    }
    let chosen = match prefetched_chosen {
        Some(chosen) => chosen,
        None => {
            if let Some((cache, lease, _)) = &persistence {
                cache.chosen(lease).await.ok().flatten()
            } else {
                None
            }
        }
    };
    let saved = match &folder_id {
        Some(id) => match subtitles::saved_poster_identity(engine, id, &name).await {
            Ok(saved) => saved,
            Err(_) if chosen.is_some() => None,
            Err(_) => return Json(json!({"posterPath":null,"retryable":true})).into_response(),
        },
        None => None,
    };
    let folder = folder_id.map(|id| {
        let (engine, cid, name) = (engine.clone(), id.clone(), name.clone());
        (
            id,
            async move { subtitles::folder_episodes(&engine, &cid, &name).await }.boxed(),
        )
    });

    let known = saved.as_ref().and_then(|(identity, _)| {
        super::cloud_posters::artwork_key(
            &json!({"mediaType":identity.media_type,"id":identity.tmdb_id}),
        )
    });
    let pinned = if let (Some((cache, _, _)), Some(key)) = (&persistence, &known) {
        cache.artwork(key).await.ok().flatten()
    } else {
        None
    };

    let downloading = if chosen.is_none() {
        match prefetched_downloading {
            Some(found) => found,
            None => match &download_hash {
                Some(hash) => match saved_download(engine, hash).await {
                    Ok(found) => found,
                    Err(()) => {
                        return Json(json!({"posterPath":null,"retryable":true})).into_response()
                    }
                },
                None => None,
            },
        }
    } else {
        None
    };
    let downloading_session = downloading.as_ref().map(|(_, session)| session.clone());
    let downloading_chosen = downloading.map(|(chosen, _)| chosen);

    if persistence.is_none() {
        if let Some(value) = downloading_chosen
            .as_ref()
            .and_then(|chosen| chosen.answer())
        {
            if downloading_session.as_ref().is_some_and(|session| {
                super::cloud::cloud(engine).current_session().as_ref() != Some(session)
            }) {
                return Json(json!({"posterPath":null,"retryable":true})).into_response();
            }
            return Json(value).into_response();
        }
    }

    let kept = chosen
        .as_ref()
        .or(downloading_chosen.as_ref())
        .and_then(|chosen| chosen.answer());
    let selected = chosen.map(|chosen| chosen.identity);
    let downloading = downloading_chosen.map(|chosen| chosen.identity);
    let selected_pinned = if pinned.is_none() && kept.is_none() {
        if let (Some((cache, _, _)), Some(identity)) =
            (&persistence, selected.as_ref().or(downloading.as_ref()))
        {
            match super::cloud_posters::artwork_key(
                &json!({"mediaType":identity.media_type,"id":identity.tmdb_id}),
            ) {
                Some(key) => cache.artwork(&key).await.ok().flatten(),
                None => None,
            }
        } else {
            None
        }
    } else {
        None
    };
    let mut poster = if let Some(art) = &pinned {
        PosterAnswer {
            value: art.metadata.clone(),
            retryable: false,
        }
    } else if let Some(value) = kept {
        PosterAnswer {
            value,
            retryable: false,
        }
    } else if let Some(art) = &selected_pinned {
        PosterAnswer {
            value: art.metadata.clone(),
            retryable: false,
        }
    } else {
        resolver(engine)
            .resolve_saved_answer(
                &name,
                folder,
                saved
                    .as_ref()
                    .map(|(identity, _)| identity.clone())
                    .or(selected.clone())
                    .or(downloading.clone()),
            )
            .await
    };
    if saved.as_ref().is_some_and(|(_, session)| {
        super::cloud::cloud(engine).current_session().as_ref() != Some(session)
    }) || downloading_session.as_ref().is_some_and(|session| {
        super::cloud::cloud(engine).current_session().as_ref() != Some(session)
    }) {
        return Json(json!({"posterPath":null,"retryable":true})).into_response();
    }
    if let Some((cache, lease, session)) = persistence {
        if super::cloud::cloud(engine).current_session().as_ref() != Some(&session) {
            return Json(json!({"posterPath":null,"retryable":true})).into_response();
        }
        if let Some(key) = super::cloud_posters::artwork_key(&poster.value) {
            let lock = cache.lock(&key);
            let _guard = lock.lock().await;
            let art =
                match cache.artwork(&key).await {
                    Ok(Some(art)) => Some(art),
                    _ => match poster.value["posterPath"].as_str() {
                        Some(path) => super::cloud_posters::fetch(engine, path).await.ok().map(
                            |(bytes, mime)| super::cloud_posters::Artwork {
                                metadata: poster.value.clone(),
                                bytes,
                                mime,
                            },
                        ),
                        None => None,
                    },
                };
            if super::cloud::cloud(engine).current_session().as_ref() != Some(&session) {
                return Json(json!({"posterPath":null,"retryable":true})).into_response();
            }
            match art {
                Some(art) => match cache.attach(&lease, art).await {
                    Ok(Some(value)) => poster.value = value,
                    Ok(None) => {
                        return Json(json!({"posterPath":null,"retryable":true})).into_response()
                    }
                    Err(_) => {}
                },
                None => return Json(json!({"posterPath":null,"retryable":true})).into_response(),
            }
        }
    }
    if downloading_session.as_ref().is_some_and(|session| {
        super::cloud::cloud(engine).current_session().as_ref() != Some(session)
    }) {
        return Json(json!({"posterPath":null,"retryable":true})).into_response();
    }
    Json(if !poster.value.is_null() { poster.value }

        else if let Some(identity) = downloading.filter(|identity| matches!(identity.media_type.as_str(), "movie" | "tv")) {
            let mut value = json!({"posterPath":null,"title":identity.title,"year":identity.year.map(|year| year.to_string()),"mediaType":identity.media_type,"id":identity.tmdb_id});
            if poster.retryable { value["retryable"] = json!(true); }
            value
        }
        else if poster.retryable { json!({ "posterPath": null, "retryable": true }) }
        else { json!({ "posterPath": null }) }).into_response()
}

async fn guangya_poster(
    engine: &Shared,
    owner: &str,
    item: Option<String>,
    name: &str,
    hash: Option<String>,
    cached_only: bool,
) -> Response {
    use super::cloud_posters::Known;
    let cache = super::cloud_posters::cache(engine);

    let mut known = None;
    if let Some(item) = item {
        if let Ok(Some(lease)) = cache.lease(owner, &item, name).await {
            known = cache.chosen(&lease).await.ok().flatten().map(Known::Chosen);
        }
    }
    if known.is_none() {
        if hash.is_none() {
            if let Ok(Some(value)) = cache.named(owner, name).await {
                return Json(value).into_response();
            }
        }
        let Ok(found) = cache.known_release(owner, hash, name).await else {
            return Json(json!({"posterPath":null,"retryable":true})).into_response();
        };
        known = found;
    }
    let identity = match known {
        Some(Known::Pinned(key)) => {
            if let Ok(Some(value)) = cache.pinned(&key).await {
                return Json(keep_guangya(engine, owner, name, value).await).into_response();
            }
            Known::Pinned(key).identity()
        }
        Some(Known::Chosen(chosen)) => {
            if let Some(value) = chosen.answer() {
                if cached_only {
                    if let Some(key) = super::cloud_posters::artwork_key(&value) {
                        if let Ok(Some(art)) = cache.artwork(&key).await {
                            if let Ok(Some(kept)) = cache.keep_named(owner, name, art).await {
                                return Json(kept).into_response();
                            }
                        }
                    }
                    return Json(json!({"posterPath":null,"retryable":true,"notSaved":true}))
                        .into_response();
                }
                return Json(keep_guangya(engine, owner, name, value).await).into_response();
            }
            Some(chosen.identity)
        }
        None => None,
    };
    if cached_only {
        return Json(json!({"posterPath":null,"retryable":true,"notSaved":true})).into_response();
    }
    let mut poster = resolver(engine)
        .resolve_saved_answer(name, None, identity.clone())
        .await;

    if poster.value.is_null() && !poster.retryable && identity.is_none() {
        if let Ok(input) = shared::call("cloud-posters.releaseQueries", json!([name])).await {
            let list = |key: &str| -> Vec<String> {
                input[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            };
            if let Ok(Some(found)) = cache
                .known_title(owner, list("queries"), list("yearHints"))
                .await
            {
                if let Known::Pinned(key) = &found {
                    if let Ok(Some(value)) = cache.pinned(key).await {
                        return Json(keep_guangya(engine, owner, name, value).await)
                            .into_response();
                    }
                }
                let found = match found {
                    Known::Chosen(chosen) => match chosen.answer() {
                        Some(value) => {
                            return Json(keep_guangya(engine, owner, name, value).await)
                                .into_response()
                        }
                        None => Some(chosen.identity),
                    },
                    other => other.identity(),
                };
                poster = resolver(engine)
                    .resolve_saved_answer(name, None, found)
                    .await;
            }
        }
    }
    Json(if !poster.value.is_null() {
        keep_guangya(engine, owner, name, poster.value).await
    } else if poster.retryable {
        json!({"posterPath":null,"retryable":true})
    } else {
        json!({"posterPath":null})
    })
    .into_response()
}

async fn keep_guangya(engine: &Shared, owner: &str, name: &str, mut value: Value) -> Value {
    let cache = super::cloud_posters::cache(engine);
    let Some(key) = super::cloud_posters::artwork_key(&value) else {
        return value;
    };
    if let Some(obj) = value.as_object_mut() {
        obj.remove("cloudPosterKey");
        obj.remove("retryable");
    }
    let art = match cache.artwork(&key).await {
        Ok(Some(art)) => Some(art),
        _ => match value["posterPath"].as_str() {
            Some(path) => {
                super::cloud_posters::fetch(engine, path)
                    .await
                    .ok()
                    .map(|(bytes, mime)| super::cloud_posters::Artwork {
                        metadata: value.clone(),
                        bytes,
                        mime,
                    })
            }
            None => None,
        },
    };
    match art {
        Some(art) => cache
            .keep_named(owner, name, art)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| {
                value["retryable"] = json!(true);
                value
            }),
        None => {
            value["retryable"] = json!(true);
            value
        }
    }
}

async fn saved_download(
    engine: &Shared,
    hash: &str,
) -> Result<Option<(super::cloud_posters::Chosen, String)>, ()> {
    let cloud = super::cloud::cloud(engine);
    let auth = cloud
        .read_latest(&super::cloud::Ctx::default())
        .await
        .ok()
        .filter(|auth| auth.ok())
        .ok_or(())?;
    let owner = subtitles::account(&auth).map_err(|_| ())?;
    let found = super::cloud_posters::cache(engine)
        .saved(&owner, hash)
        .await
        .map_err(|_| ())?;
    if cloud.current_session().as_ref() != Some(&auth.session) {
        return Err(());
    }
    Ok(found.map(|chosen| (chosen, auth.session)))
}

async fn cloud_poster_image(State(engine): State<Shared>, RawQuery(raw): RawQuery) -> Response {
    let query = Query::parse(raw.as_deref());
    let Some(key) = query
        .single("key")
        .filter(|key| crate::re!(r"^(?:movie|tv)/[1-9][0-9]{0,9}$").is_match(key))
    else {
        return super::json_error(http::StatusCode::BAD_REQUEST, "Invalid poster identity.");
    };
    match super::cloud_posters::cache(&engine).artwork(&key).await {
        Ok(Some(art)) => ([(http::header::CONTENT_TYPE, art.mime)], art.bytes).into_response(),
        Ok(None) => super::json_error(
            http::StatusCode::NOT_FOUND,
            "Cached Cloud poster is unavailable.",
        ),
        Err(_) => super::json_error(
            http::StatusCode::SERVICE_UNAVAILABLE,
            "Local artwork cache is unavailable.",
        ),
    }
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/suggestions", get(suggestions))
        .route("/api/115/poster", get(cloud_poster))
        .route("/api/115/poster-image", get(cloud_poster_image))
}
