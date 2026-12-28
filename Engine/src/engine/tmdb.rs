use super::breaker;
use super::credentials;
use super::jsv;
use super::Shared;
use axum::extract::{RawQuery, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures::future::{BoxFuture, FutureExt, Shared as SharedFuture};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const API: &str = "https://api.themoviedb.org/3";
pub const API_HOST: &str = "api.themoviedb.org";

#[derive(Debug, Clone)]
pub enum FetchError {
    Status(u16),
    Timeout,
    Transport,
}

impl FetchError {
    pub fn kind(&self) -> Option<breaker::tmdb::Kind> {
        match self {
            FetchError::Status(status) if *status >= 500 => Some(breaker::tmdb::Kind::Hard),
            FetchError::Status(_) => None,
            FetchError::Timeout => Some(breaker::tmdb::Kind::Timeout),
            FetchError::Transport => Some(breaker::tmdb::Kind::Hard),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            FetchError::Status(status) => format!("HTTP {status}"),
            FetchError::Timeout => "no answer in time".into(),
            FetchError::Transport => "no response (connection failed)".into(),
        }
    }

    pub fn trips_domain(&self) -> bool {
        !matches!(self, FetchError::Status(status) if *status < 500)
    }
}

pub fn query_pairs(params: &Map<String, Value>) -> Vec<(String, String)> {
    params
        .iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| (k.clone(), jsv::string(Some(v))))
        .collect()
}

pub async fn fetch_url(
    engine: &Shared,
    url: &str,
    params: &Map<String, Value>,
    token: &str,
    timeout: Duration,
) -> Result<Value, FetchError> {
    let mut parsed = url::Url::parse(url).map_err(|_| FetchError::Transport)?;
    let pairs = query_pairs(params);
    if !pairs.is_empty() {
        parsed.query_pairs_mut().extend_pairs(pairs);
    }
    let client = engine
        .net
        .client(&parsed, None)
        .await
        .map_err(|_| FetchError::Transport)?;
    let request = client
        .get(parsed)
        .bearer_auth(token)
        .timeout(timeout)
        .build()
        .map_err(|_| FetchError::Transport)?;
    let response =
        crate::engine::search::http::execute_with_handshake_retry(&client, request, timeout)
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    FetchError::Timeout
                } else {
                    FetchError::Transport
                }
            })?;
    let status = response.status();
    if !status.is_success() {
        return Err(FetchError::Status(status.as_u16()));
    }
    let bytes = read_capped(response, MAX_BODY).await?;
    Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

pub const MAX_BODY: usize = 8 * 1024 * 1024;

pub async fn read_capped(
    mut response: reqwest::Response,
    cap: usize,
) -> Result<Vec<u8>, FetchError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| {
        if e.is_timeout() {
            FetchError::Timeout
        } else {
            FetchError::Transport
        }
    })? {
        if body.len() + chunk.len() > cap {
            return Err(FetchError::Transport);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub async fn fetch(
    engine: &Shared,
    endpoint: &str,
    params: &Map<String, Value>,
    token: &str,
    timeout: Duration,
) -> Result<Value, FetchError> {
    fetch_url(engine, &api_url(engine, endpoint), params, token, timeout).await
}

pub fn api_url(engine: &Shared, endpoint: &str) -> String {
    #[cfg(any())]
    if let Some(base) = engine.config.raw("TBOT_TEST_TMDB_URL") {
        return format!("{base}{endpoint}");
    }
    let _ = engine;
    format!("{API}{endpoint}")
}

pub fn with_language(params: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("language".into(), json!("en-US"));
    for (k, v) in params {
        out.insert(k.clone(), v.clone());
    }
    out
}

pub async fn tmdb_get(
    engine: &Shared,
    endpoint: &str,
    params: &Map<String, Value>,
    timeout: Duration,
) -> Option<Value> {
    let token = credentials::tmdb_read_token(engine);
    if token.is_empty() {
        return None;
    }
    if !breaker::domain_online(API_HOST) {
        return None;
    }
    match fetch(engine, endpoint, &with_language(params), &token, timeout).await {
        Ok(value) => Some(value),
        Err(error) => {
            crate::log::log(format!("[TMDb] {endpoint} failed: {}", error.describe()));
            if error.trips_domain() {
                breaker::mark_domain_failed(API_HOST);
            }
            None
        }
    }
}

const TV_META_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const TV_META_MAX: usize = 512;

struct MetaEntry {
    value: Value,
    expires: Instant,
}

type PendingMeta = SharedFuture<BoxFuture<'static, Value>>;

static TV_META_CACHE: Lazy<Mutex<HashMap<(String, String), MetaEntry>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
static TV_META_PENDING: Lazy<Mutex<HashMap<(String, String), PendingMeta>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

fn empty_meta() -> Value {
    json!({ "found": false, "numberOfSeasons": null, "seasons": [] })
}

struct CleanPatterns {
    parens: Regex,
    brackets: Regex,
    lenticular: Regex,
    season: Regex,
    cjk_season: Regex,
    cjk_total: Regex,
    cjk_complete: Regex,
    cjk_updated: Regex,
    cjk_genre: Regex,
    source_op: Regex,
    quality: Regex,
    punctuation: Regex,
    spaces: Regex,
}

static CLEAN: Lazy<CleanPatterns> = Lazy::new(|| {
    CleanPatterns {
    parens: Regex::new(r"\([^)]*\)").unwrap(),
    brackets: Regex::new(r"\[[^\]]*\]").unwrap(),
    lenticular: Regex::new("\u{3010}[^\u{3011}]*\u{3011}").unwrap(),
    season: Regex::new(r"(?i)(?-u:\b)(season\s*[0-9]+|s[0-9]+e[0-9]+|s[0-9]+|ep[0-9]+|episode\s*[0-9]+)(?-u:\b)").unwrap(),
    cjk_season: Regex::new("第[0-9一二三四五六七八九十百]+[季期集]").unwrap(),
    cjk_total: Regex::new("[全共][0-9一二三四五六七八九十百]+集").unwrap(),
    cjk_complete: Regex::new("[0-9一二三四五六七八九十百]+集全").unwrap(),
    cjk_updated: Regex::new("更新至[0-9一二三四五六七八九十百]+集").unwrap(),
    cjk_genre: Regex::new(r"美剧|日剧|韩剧|英剧|泰剧|国产剧|港剧|台剧|新剧|海外剧|动画剧集").unwrap(),
    source_op: Regex::new(r"(?i)(?:^|\s)(?:source:(?:mini4k|alist|115|115api|knaben|solidtorrents)|(?:mini4k|alist|115api|knaben|solidtorrents))(?:\s|$)").unwrap(),
    quality: Regex::new(r"(?i)(?-u:\b)(4k|2160p|1080p|720p|480p|remux|bluray|blu-ray|web-dl|webrip|hdrip|hdtv|x264|x265|h264|h265|hevc|ddp5\.1|ddp|atmos|hdr|dv|dovi)(?-u:\b)").unwrap(),
    punctuation: Regex::new(r"[:.\-]").unwrap(),
    spaces: Regex::new(r"\s+").unwrap(),
}
});

fn strip_cjk_genre_terms(re: &Regex, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for m in re.find_iter(text) {
        let prev_word = text[..m.start()]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        let next_word = text[m.end()..]
            .chars()
            .next()
            .is_some_and(char::is_alphanumeric);
        if !prev_word && !next_word {
            out.push_str(&text[last..m.start()]);
            out.push(' ');
            last = m.end();
        }
    }
    out.push_str(&text[last..]);
    out
}

pub fn clean_query_for_tmdb(query: &str) -> String {
    if query.is_empty() {
        return String::new();
    }
    let p = &*CLEAN;
    let mut clean = p.parens.replace_all(query, " ").into_owned();
    clean = p.brackets.replace_all(&clean, " ").into_owned();
    clean = p.lenticular.replace_all(&clean, " ").into_owned();
    clean = p.season.replace_all(&clean, " ").into_owned();
    for re in [&p.cjk_season, &p.cjk_total, &p.cjk_complete, &p.cjk_updated] {
        clean = re.replace_all(&clean, " ").into_owned();
    }
    clean = strip_cjk_genre_terms(&p.cjk_genre, &clean);
    clean = p.source_op.replace_all(&clean, " ").into_owned();
    for re in [&p.quality, &p.punctuation] {
        clean = re.replace_all(&clean, " ").into_owned();
    }
    clean = p.spaces.replace_all(&clean, " ").into_owned();
    jsv::trim(&clean).to_string()
}

fn valid_date(value: Option<&Value>) -> String {
    let text = value.and_then(Value::as_str).unwrap_or("").trim();
    let date = text.get(..10).unwrap_or("");
    let b = date.as_bytes();
    if b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
    {
        date.to_string()
    } else {
        String::new()
    }
}

#[derive(Clone)]
struct AirEpisode {
    season: i64,
    episode: i64,
    air_date: String,
    finale: bool,
}

impl AirEpisode {
    fn from_value(raw: Option<&Value>) -> Option<Self> {
        let raw = raw?;
        let season = raw
            .get("season_number")
            .and_then(Value::as_i64)
            .filter(|n| *n > 0)?;
        let episode = raw
            .get("episode_number")
            .and_then(Value::as_i64)
            .filter(|n| *n > 0)?;
        let finale = raw.get("episode_type").and_then(Value::as_str) == Some("finale");
        Some(Self {
            season,
            episode,
            air_date: valid_date(raw.get("air_date")),
            finale,
        })
    }

    fn order(&self) -> (i64, i64) {
        (self.season, self.episode)
    }
}

fn season_finished(detail: &Value, season: &Value, today: &str) -> bool {
    let Some(season_num) = season
        .get("season_number")
        .and_then(Value::as_i64)
        .filter(|n| *n > 0)
    else {
        return false;
    };
    let Some(episode_count) = season
        .get("episode_count")
        .and_then(Value::as_i64)
        .filter(|n| *n > 0)
    else {
        return false;
    };
    let air_date = valid_date(season.get("air_date"));
    if !air_date.is_empty() && air_date.as_str() > today {
        return false;
    }
    let mut last = AirEpisode::from_value(detail.get("last_episode_to_air"));
    let mut next = AirEpisode::from_value(detail.get("next_episode_to_air"));

    if let Some(ep) = next
        .clone()
        .filter(|e| !e.air_date.is_empty() && e.air_date.as_str() <= today)
    {
        if last.as_ref().is_none_or(|l| l.order() < ep.order()) {
            last = Some(ep);
        }
        next = None;
    }
    if next.as_ref().is_some_and(|n| n.season == season_num) {
        return false;
    }
    if let Some(l) = last {
        if l.season > season_num {
            return true;
        }
        if l.season == season_num {
            return l.finale
                || l.episode >= episode_count
                || next.as_ref().is_some_and(|n| n.season > season_num);
        }
        return false;
    }
    if next.as_ref().is_some_and(|n| n.season > season_num) {
        return !air_date.is_empty() && air_date.as_str() <= today;
    }

    let later_season_aired =
        detail
            .get("seasons")
            .and_then(Value::as_array)
            .is_some_and(|seasons| {
                seasons.iter().any(|other| {
                    other
                        .get("season_number")
                        .and_then(Value::as_i64)
                        .is_some_and(|n| n > season_num)
                        && {
                            let d = valid_date(other.get("air_date"));
                            !d.is_empty() && d.as_str() <= today
                        }
                })
            });
    if later_season_aired && !air_date.is_empty() && air_date.as_str() <= today {
        return true;
    }
    matches!(
        detail.get("status").and_then(Value::as_str),
        Some("Ended" | "Canceled")
    ) && !air_date.is_empty()
        && air_date.as_str() <= today
}

fn tv_seasons(detail: &Value, today: &str) -> Vec<Value> {
    detail
        .get("seasons")
        .and_then(Value::as_array)
        .map(|seasons| {
            seasons
                .iter()
                .filter(|s| s.is_object() && s.get("season_number").map(Value::is_number).unwrap_or(false))
                .map(|s| {
                    let episodes = s.get("episode_count").filter(|v| jsv::truthy(Some(v))).cloned().unwrap_or(Value::Null);
                    let name = s.get("name").filter(|v| jsv::truthy(Some(v))).cloned().unwrap_or(Value::Null);
                    let finished = season_finished(detail, s, today);
                    json!({ "season": s["season_number"], "episodes": episodes, "name": name, "finished": finished })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn best_tv_result(
    search: &Value,
    title: &str,
    year: Option<i64>,
) -> Result<Option<Value>, FetchError> {
    if !search.is_object() {
        return Err(FetchError::Transport);
    }
    let key = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let wanted = key(title);
    let mut matches = search["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| {
            !wanted.is_empty()
                && row["id"].as_i64().is_some_and(|id| id > 0)
                && year.is_none_or(|y| first_air_year(row) == Some(y))
                && ["name", "original_name"]
                    .iter()
                    .any(|field| row[field].as_str().is_some_and(|s| key(s) == wanted))
        });
    let best = matches.next();
    Ok(if matches.next().is_none() {
        best.cloned()
    } else {
        None
    })
}

fn first_air_year(row: &Value) -> Option<i64> {
    row["first_air_date"].as_str()?.get(..4)?.parse().ok()
}

fn verified_season_count(detail: &Value) -> Option<i64> {
    let count = detail["number_of_seasons"].as_i64().filter(|n| *n > 0)?;
    let seasons = detail["seasons"].as_array()?;
    let numbers: std::collections::HashSet<_> = seasons
        .iter()
        .filter_map(|s| s["season_number"].as_i64().filter(|n| *n > 0))
        .collect();
    (numbers.len() as i64 == count && numbers.iter().all(|n| *n <= count)).then_some(count)
}

fn tv_meta_from_detail(best: &Value, detail: &Value) -> Result<Value, FetchError> {
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    tv_meta_from_detail_on(best, detail, &today)
}

fn tv_meta_from_detail_on(best: &Value, detail: &Value, today: &str) -> Result<Value, FetchError> {
    if !detail.is_object() {
        return Err(FetchError::Transport);
    }
    let id = best.get("id").cloned().unwrap_or(Value::Null);
    let seasons = tv_seasons(detail, today);
    let counted = seasons
        .iter()
        .filter(|s| s["season"].as_f64().map(|n| n > 0.0).unwrap_or(false))
        .count();
    let number = match detail.get("number_of_seasons") {
        Some(v) if jsv::truthy(Some(v)) => v.clone(),
        _ if counted > 0 => json!(counted),
        _ => Value::Null,
    };
    let name = jsv::or(&[detail.get("name"), best.get("name")])
        .filter(|v| jsv::truthy(Some(v)))
        .cloned()
        .unwrap_or(Value::Null);
    Ok(
        json!({ "found": true, "tmdbId": id, "name": name, "numberOfSeasons": number, "seasons": seasons,
        "seasonCountVerified": verified_season_count(detail).is_some() }),
    )
}

fn put_tv_meta(
    cache: &mut HashMap<(String, String), MetaEntry>,
    key: (String, String),
    value: Value,
    ttl: Duration,
) {
    let now = Instant::now();
    if cache.len() >= TV_META_MAX {
        cache.retain(|_, entry| entry.expires > now);
        if cache.len() >= TV_META_MAX {
            cache.clear();
        }
    }
    cache.insert(
        key,
        MetaEntry {
            value,
            expires: now + ttl,
        },
    );
}

pub(crate) fn cache_identity_tv_meta(token: &str, selected: &Value, detail: &Value) -> Option<i64> {
    let id = selected["id"].as_i64().filter(|id| *id > 0)?;
    if token.is_empty() || detail["id"] != id {
        return None;
    }
    let meta = tv_meta_from_detail(selected, detail).ok()?;
    if meta["seasonCountVerified"] != true {
        return None;
    }
    let count = meta["numberOfSeasons"].as_i64();
    put_tv_meta(
        &mut TV_META_CACHE.lock(),
        (token.into(), format!("id:{id}")),
        meta,
        TV_META_TTL,
    );
    count
}

fn tv_meta_ttl(result: &Result<Option<Value>, FetchError>) -> Duration {
    if result.is_ok() {
        TV_META_TTL
    } else {
        Duration::from_secs(60)
    }
}

pub async fn get_tmdb_tv_meta(engine: &Shared, title: &str, year: Option<i64>) -> Value {
    let parsed = super::search::library::search::parse_query_operators(title, "All");
    let year = year.filter(|y| *y != 0).or(parsed.requested_release_year);
    lookup_tv_meta(engine, &parsed.title_with_year, year, None).await
}

async fn lookup_tv_meta(
    engine: &Shared,
    title: &str,
    year: Option<i64>,
    tmdb_id: Option<i64>,
) -> Value {
    let token = credentials::tmdb_read_token(engine);
    if title.is_empty() || token.is_empty() {
        return empty_meta();
    }
    let mut cleaned = clean_query_for_tmdb(title);
    if cleaned.is_empty() {
        cleaned = jsv::trim(title).to_string();
    }
    if cleaned.is_empty() {
        return empty_meta();
    }

    let lookup = match tmdb_id {
        Some(id) => format!("id:{id}"),
        None => format!(
            "{}|{}",
            cleaned.to_lowercase().chars().take(200).collect::<String>(),
            year.map(|y| y.to_string()).unwrap_or_default()
        ),
    };
    let key = (token.clone(), lookup);
    if let Some(hit) = TV_META_CACHE.lock().get(&key) {
        if Instant::now() < hit.expires {
            return hit.value.clone();
        }
    }
    let shared = {
        let mut pending = TV_META_PENDING.lock();
        if let Some(existing) = pending.get(&key) {
            existing.clone()
        } else {
            if let Some(hit) = TV_META_CACHE.lock().get(&key) {
                if Instant::now() < hit.expires {
                    return hit.value.clone();
                }
            }
            if !breaker::tmdb::online() {
                return empty_meta();
            }
            let engine = engine.clone();
            let title_owned = title.to_string();
            let task_key = key.clone();
            let handle = tokio::spawn(async move {
                let timeout = Duration::from_secs(6);
                let result = async {
                    let best = if let Some(id) = tmdb_id {
                        json!({ "id": id, "name": cleaned })
                    } else {
                        let mut params = Map::new();
                        params.insert("query".into(), json!(cleaned));
                        params.insert("include_adult".into(), json!("true"));
                        if let Some(year) = year {
                            params.insert("first_air_date_year".into(), json!(year));
                        }
                        let search = fetch(&engine, "/search/tv", &params, &token, timeout).await?;
                        let Some(best) = best_tv_result(&search, &cleaned, year)? else {
                            breaker::tmdb::succeeded();
                            return Ok(None);
                        };
                        best
                    };
                    let id = &best["id"];
                    let detail =
                        fetch(&engine, &format!("/tv/{id}"), &Map::new(), &token, timeout).await?;
                    if detail.get("id") != Some(id)
                        || (tmdb_id.is_none()
                            && year
                                .zip(first_air_year(&detail))
                                .is_some_and(|(a, b)| a != b))
                    {
                        return Err(FetchError::Transport);
                    }
                    let meta = tv_meta_from_detail(&best, &detail)?;

                    breaker::tmdb::succeeded();
                    Ok::<_, FetchError>(Some(meta))
                }
                .await;
                let ttl = tv_meta_ttl(&result);
                let (value, is_error) = match result {
                    Ok(Some(value)) => (value, false),
                    Ok(None) => (empty_meta(), false),
                    Err(error) => {
                        breaker::tmdb::failed(error.kind());
                        crate::log::log(format!(
                            "[Database] TMDb TV meta lookup failed for \"{}\": {:?}",
                            crate::log::redact(&title_owned),
                            error
                        ));
                        (empty_meta(), true)
                    }
                };
                let mut pending = TV_META_PENDING.lock();
                let returned = {
                    let mut cache = TV_META_CACHE.lock();
                    let now = Instant::now();
                    let preserve = is_error
                        .then(|| {
                            cache
                                .get(&task_key)
                                .filter(|existing| {
                                    now < existing.expires
                                        && existing.value.get("found") == Some(&Value::Bool(true))
                                })
                                .map(|existing| existing.value.clone())
                        })
                        .flatten();
                    if let Some(kept) = preserve {
                        kept
                    } else {
                        put_tv_meta(&mut cache, task_key.clone(), value.clone(), ttl);
                        value
                    }
                };
                pending.remove(&task_key);
                returned
            });
            let owner_key = key.clone();
            let future: BoxFuture<'static, Value> = async move {
                handle.await.unwrap_or_else(|_| {
                    TV_META_PENDING.lock().remove(&owner_key);
                    empty_meta()
                })
            }
            .boxed();
            let shared = future.shared();
            pending.insert(key, shared.clone());
            shared
        }
    };
    shared.await
}

pub struct Query(Vec<(String, String)>);

impl Query {
    pub fn parse(raw: Option<&str>) -> Self {
        Query(
            url::form_urlencoded::parse(raw.unwrap_or("").as_bytes())
                .into_owned()
                .collect(),
        )
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let values: Vec<&str> = self
            .0
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .collect();
        if values.is_empty() {
            None
        } else {
            Some(values.join(","))
        }
    }

    pub fn single(&self, name: &str) -> Option<String> {
        let mut values = self.0.iter().filter(|(k, _)| k == name);
        let first = values.next()?;
        if values.next().is_some() {
            return None;
        }
        Some(first.1.clone())
    }

    pub fn object(&self) -> Map<String, Value> {
        let mut out = Map::new();
        for (key, _) in &self.0 {
            if !out.contains_key(key) {
                out.insert(
                    key.clone(),
                    Value::String(self.get(key).unwrap_or_default()),
                );
            }
        }
        out
    }
}

async fn tv_meta(State(engine): State<Shared>, RawQuery(raw): RawQuery) -> Response {
    let query = Query::parse(raw.as_deref());
    let title = jsv::trim(&query.get("title").unwrap_or_default()).to_string();
    let year = query
        .get("year")
        .filter(|y| !y.is_empty())
        .and_then(|y| jsv::parse_int(&y));
    if title.is_empty() {
        return Json(empty_meta()).into_response();
    }
    match query.get("tmdbId") {
        Some(raw) => match raw.parse::<i64>().ok().filter(|id| *id > 0) {
            Some(id) => Json(lookup_tv_meta(&engine, &title, year, Some(id)).await).into_response(),
            None => Json(empty_meta()).into_response(),
        },
        None => Json(get_tmdb_tv_meta(&engine, &title, year).await).into_response(),
    }
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/api/tv-meta", get(tv_meta))
}
