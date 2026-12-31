mod details;
mod disk;
mod feed;
mod likes;
mod routes;

pub(crate) async fn cloud_poster_bytes(
    engine: &super::Shared,
    path: &str,
) -> Result<(axum::body::Bytes, String), ()> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("path", path)
        .append_pair("size", "w342")
        .finish();
    let response = routes::image(
        axum::extract::State(engine.clone()),
        axum::extract::RawQuery(Some(query)),
    )
    .await;
    if !response.status().is_success() {
        return Err(());
    }
    let mime = response
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .ok_or(())?
        .to_owned();
    let body = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .map_err(|_| ())?;
    Ok((body, mime))
}
mod rows;
mod series;

mod watch;

pub use likes::{FileStore, LikesStore};
pub use routes::routes;
#[cfg(test)]
pub use routes::shutdown;

use super::jsv::{self, num, or, slice16, string, string_or, truthy};
use super::tmdb;
use chrono::{DateTime, Datelike, Local, NaiveDate};
use futures::future::{BoxFuture, FutureExt, Shared as SharedFuture};
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use rand::seq::SliceRandom;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

const DAY: i64 = 86_400_000;
const MINUTES_15: i64 = 15 * 60_000;
const ROWS: &[&str] = &[
    "trending",
    "for-you",
    "digital",
    "cinema",
    "new-tv",
    "popular-movies",
    "popular-tv",
    "top-rated",
    "likes",
];
const MEDIA: &[&str] = &["all", "movie", "tv"];

pub type Title = Map<String, Value>;

#[derive(Clone, Debug)]
pub struct Failure {
    pub status: u16,
    pub message: String,
}

impl Failure {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Failure {
            status,
            message: message.into(),
        }
    }
}

type Fut = BoxFuture<'static, Result<Value, Failure>>;
pub type RequestFn = Arc<dyn Fn(String, Map<String, Value>) -> Fut + Send + Sync>;
pub type NowFn = Arc<dyn Fn() -> DateTime<Local> + Send + Sync>;

fn is_type(value: &str) -> bool {
    value == "movie" || value == "tv"
}

pub fn key_of(title: &Map<String, Value>) -> String {
    format!(
        "{}:{}",
        string(title.get("mediaType")),
        string(title.get("id"))
    )
}

pub fn today(now: DateTime<Local>) -> String {
    format!("{:04}-{:02}-{:02}", now.year(), now.month(), now.day())
}

static DATE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$").unwrap());
static ARTWORK: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^/[a-zA-Z0-9_-]+\.(?:jpg|jpeg|png|webp)$").unwrap());

pub fn valid_date(value: Option<&Value>) -> String {
    let date = slice16(&string_or(&[value]), 10);
    if DATE.is_match(&date) && NaiveDate::parse_from_str(&date, "%Y-%m-%d").is_ok() {
        date
    } else {
        String::new()
    }
}

pub fn artwork(value: Option<&Value>) -> Value {
    match value {
        Some(Value::String(s)) if ARTWORK.is_match(s) => Value::String(s.clone()),
        _ => Value::Null,
    }
}

fn clamp(value: f64, low: f64, high: f64) -> f64 {
    value.min(high).max(low)
}

fn number_or_zero(value: Option<&Value>) -> f64 {
    let n = jsv::number(value);
    if n.is_nan() || n == 0.0 {
        0.0
    } else {
        n
    }
}

pub fn normalize(raw: &Value, kind: &str, date: &str) -> Option<Title> {
    let title = normalize_watchlist(raw, kind, date)?;
    (s(&title, "releaseStatus") == "released").then_some(title)
}

fn normalize_watchlist(raw: &Value, kind: &str, date: &str) -> Option<Title> {
    let raw = raw.as_object()?;
    let g = |k: &str| raw.get(k);
    let fallback = Value::String(kind.to_string());
    let media = match or(&[g("mediaType"), g("media_type"), Some(&fallback)]) {
        Some(Value::String(s)) if is_type(s) => s.clone(),
        _ => return None,
    };
    let id = jsv::number(g("id"));
    let release = valid_date(or(&[
        g("releaseDate"),
        g("release_date"),
        g("first_air_date"),
    ]));
    let title = slice16(jsv::trim(&string_or(&[g("title"), g("name")])), 500);
    if !jsv::is_safe_integer(id) || id < 1.0 || title.is_empty() || truthy(g("adult")) {
        return None;
    }
    let search_title = if truthy(g("searchTitle")) {
        string(g("searchTitle"))
    } else {
        title.clone()
    };
    let original = match or(&[g("originalTitle"), g("original_title"), g("original_name")]) {
        Some(v) if truthy(Some(v)) => string(Some(v)),
        _ => title.clone(),
    };
    let genres: Vec<Value> = match or(&[g("genre_ids"), g("genres")]) {
        Some(Value::Array(list)) => list
            .iter()
            .map(|genre| {
                let id = genre
                    .as_object()
                    .and_then(|o| o.get("id"))
                    .filter(|v| truthy(Some(v)));
                jsv::number(Some(id.unwrap_or(genre)))
            })
            .filter(|n| jsv::is_safe_integer(*n) && *n > 0.0)
            .take(30)
            .map(num)
            .collect(),
        _ => Vec::new(),
    };
    let mut out = Map::new();
    out.insert("id".into(), num(id));
    out.insert("mediaType".into(), Value::String(media));
    out.insert("title".into(), Value::String(title));
    out.insert(
        "searchTitle".into(),
        Value::String(slice16(&search_title, 500)),
    );
    out.insert(
        "originalTitle".into(),
        Value::String(slice16(&original, 500)),
    );
    out.insert(
        "year".into(),
        Value::String(release.get(..4).unwrap_or("").to_string()),
    );
    out.insert(
        "releaseStatus".into(),
        json!(release_status(&release, date)),
    );
    out.insert("releaseDate".into(), Value::String(release));
    out.insert(
        "overview".into(),
        Value::String(slice16(&string_or(&[g("overview")]), 12000)),
    );
    out.insert(
        "posterPath".into(),
        artwork(or(&[g("posterPath"), g("poster_path")])),
    );
    out.insert(
        "backdropPath".into(),
        artwork(or(&[g("backdropPath"), g("backdrop_path")])),
    );
    out.insert("genres".into(), Value::Array(genres));
    out.insert(
        "rating".into(),
        num(clamp(
            number_or_zero(jsv::nullish(&[g("rating"), g("vote_average")])),
            0.0,
            10.0,
        )),
    );
    out.insert(
        "voteCount".into(),
        num(number_or_zero(jsv::nullish(&[g("voteCount"), g("vote_count")])).max(0.0)),
    );
    out.insert(
        "popularity".into(),
        num(number_or_zero(g("popularity")).max(0.0)),
    );
    Some(out)
}

fn release_status(date: &str, today: &str) -> &'static str {
    if date.is_empty() {
        "announced-no-date"
    } else if date > today {
        "upcoming-with-date"
    } else {
        "released"
    }
}

fn f(title: &Title, key: &str) -> f64 {
    title.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn s<'a>(title: &'a Title, key: &str) -> &'a str {
    title.get(key).and_then(Value::as_str).unwrap_or("")
}

fn ord(value: f64) -> std::cmp::Ordering {
    value.partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal)
}

pub fn rank_recommendations(candidates: Vec<Title>, likes: &[Title]) -> Vec<Title> {
    let liked: HashSet<String> = likes.iter().map(key_of).collect();
    let mut counts: HashMap<String, f64> = HashMap::new();
    for title in likes {
        for genre in title
            .get("genres")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            *counts
                .entry(format!(
                    "{}:{}",
                    string(title.get("mediaType")),
                    string(Some(genre))
                ))
                .or_default() += 1.0;
        }
    }
    let mut out: Vec<Title> = candidates
        .into_iter()
        .filter(|item| !liked.contains(&key_of(item)))
        .map(|mut item| {
            let affinity: f64 = item
                .get("genres")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|genre| {
                    counts
                        .get(&format!(
                            "{}:{}",
                            string(item.get("mediaType")),
                            string(Some(genre))
                        ))
                        .copied()
                        .unwrap_or(0.0)
                })
                .sum();
            item.insert("affinity".into(), num(affinity));
            item
        })
        .collect();
    out.sort_by(|a, b| {
        ord(f(b, "matches") - f(a, "matches"))
            .then(ord(f(b, "affinity") - f(a, "affinity")))
            .then(ord(f(b, "popularity") - f(a, "popularity")))
            .then_with(|| key_of(a).cmp(&key_of(b)))
    });
    out
}

fn unique(list: Vec<Title>) -> Vec<Title> {
    let mut map: IndexMap<String, Title> = IndexMap::new();
    for item in list {
        map.insert(key_of(&item), item);
    }
    map.into_values().collect()
}

fn titles(list: &[Title]) -> Value {
    Value::Array(list.iter().cloned().map(Value::Object).collect())
}

fn items_of(value: &Value) -> Vec<Title> {
    value
        .get("items")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(|v| v.as_object().cloned()).collect())
        .unwrap_or_default()
}

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn params(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

fn interleave(lists: &[Vec<Title>]) -> Vec<Title> {
    let longest = lists.iter().map(Vec::len).max().unwrap_or(0);
    (0..longest)
        .flat_map(|i| lists.iter().filter_map(move |list| list.get(i)))
        .cloned()
        .collect()
}

fn has_more_pages(data: &Value, page: i64) -> bool {
    let total = jsv::number(data.get("total_pages"));
    let total = if total.is_nan() || total == 0.0 {
        1.0
    } else {
        total
    };
    (page as f64) < total.min(500.0)
}

fn paginate(items: &[Title], page: i64) -> (Vec<Title>, bool) {
    let start = ((page - 1) * 20) as usize;
    (
        items.iter().skip(start).take(20).cloned().collect(),
        items.len() > (page * 20) as usize,
    )
}

fn shuffle(mut items: Vec<Title>) -> Vec<Title> {
    items.shuffle(&mut rand::rng());
    items
}

type Pending = SharedFuture<Fut>;

const CACHE_ENTRIES: usize = 600;
const CACHE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Default)]
struct Cache {
    items: IndexMap<String, CacheEntry>,
    bytes: usize,
}

struct CacheEntry {
    at: i64,
    value: Arc<Value>,
    bytes: usize,
}

impl Cache {
    fn get(&self, key: &str) -> Option<(i64, Arc<Value>)> {
        self.items
            .get(key)
            .map(|entry| (entry.at, entry.value.clone()))
    }
    fn remove(&mut self, key: &str) {
        if let Some(old) = self.items.shift_remove(key) {
            self.bytes -= old.bytes;
        }
    }
    fn insert(&mut self, key: String, at: i64, value: Arc<Value>, bytes: usize) {
        self.remove(&key);
        self.items.insert(key, CacheEntry { at, value, bytes });
        self.bytes += bytes;
        while self.items.len() > CACHE_ENTRIES || (self.bytes > CACHE_BYTES && self.items.len() > 1)
        {
            let Some((_, old)) = self.items.shift_remove_index(0) else {
                break;
            };
            self.bytes -= old.bytes;
        }
    }
    fn clear(&mut self) {
        self.items.clear();
        self.bytes = 0;
    }
}

fn json_size(value: &Value) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

fn without_crew(mut value: Value) -> Value {
    for credits in ["credits", "aggregate_credits", "combined_credits"] {
        if let Some(credits) = value.get_mut(credits).and_then(Value::as_object_mut) {
            credits.remove("crew");
        }
    }
    value
}

fn compact_details(endpoint: &str, value: Value) -> Value {
    let mut value = without_crew(value);
    if endpoint.starts_with("/movie/") || endpoint.starts_with("/tv/") {
        for key in ["credits", "aggregate_credits"] {
            if let Some(cast) = value
                .get_mut(key)
                .and_then(|v| v.get_mut("cast"))
                .and_then(Value::as_array_mut)
            {
                cast.truncate(40);
                for person in cast {
                    if let Some(person) = person.as_object_mut() {
                        person.retain(|key, _| {
                            matches!(
                                key.as_str(),
                                "id" | "name" | "character" | "profile_path" | "roles"
                            )
                        });
                        if let Some(roles) = person.get_mut("roles").and_then(Value::as_array_mut) {
                            roles.truncate(2);
                            for role in roles {
                                if let Some(role) = role.as_object_mut() {
                                    role.retain(|key, _| key == "character");
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    value
}

pub struct Service {
    request: RequestFn,
    store: Arc<dyn LikesStore>,
    now: NowFn,
    cache: Mutex<Cache>,
    pending: Mutex<HashMap<String, Pending>>,
    filtered: Mutex<IndexMap<String, Arc<feed::Session>>>,
    revision: AtomicU64,
    generation: AtomicU64,
    disk: Option<disk::DiskCache>,
    badge_queue: tokio::sync::Semaphore,
    watch: watch::Watch,
}

fn stale(value: Value) -> Value {
    match value {
        Value::Array(_) => value,
        Value::Object(mut map) => {
            map.insert("stale".into(), json!(true));
            Value::Object(map)
        }
        _ => json!({ "stale": true }),
    }
}

fn check_title(kind: &str, id: f64, message: &str) -> Result<i64, Failure> {
    if !is_type(kind) || !jsv::is_safe_integer(id) || id < 1.0 {
        return Err(Failure::new(400, message));
    }
    Ok(id as i64)
}

fn tmdb_cache_key(endpoint: &str, params: &Map<String, Value>) -> String {
    format!(
        "tmdb:{endpoint}:{}",
        serde_json::to_string(params).unwrap_or_default()
    )
}

impl Service {
    pub fn new(request: RequestFn, store: Arc<dyn LikesStore>, now: NowFn) -> Arc<Self> {
        Arc::new(Service {
            request,
            store,
            now,
            cache: Mutex::new(Cache::default()),
            pending: Mutex::new(HashMap::new()),
            filtered: Mutex::new(IndexMap::new()),
            revision: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            disk: None,
            badge_queue: tokio::sync::Semaphore::new(1),
            watch: watch::Watch::new(None),
        })
    }

    fn with_disk(
        request: RequestFn,
        store: Arc<dyn LikesStore>,
        now: NowFn,
        disk: disk::DiskCache,
    ) -> Arc<Self> {
        let mut service = Self::new(request, store, now);
        Arc::get_mut(&mut service).unwrap().disk = Some(disk);
        service
    }

    fn now_ms(&self) -> i64 {
        (self.now)().timestamp_millis()
    }

    fn today(&self) -> String {
        today((self.now)())
    }

    fn days_ago(&self, days: i64) -> String {
        today((self.now)() - chrono::Duration::milliseconds(days * DAY))
    }

    fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub fn clear(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.cache.lock().clear();
        self.pending.lock().clear();
        self.filtered.lock().clear();
    }

    async fn cached(self: &Arc<Self>, key: String, ttl: i64, work: Fut) -> Result<Value, Failure> {
        let old = self.cache.lock().get(&key);
        if let Some((at, value)) = &old {
            if (0..ttl).contains(&self.now_ms().saturating_sub(*at)) {
                return Ok(value.as_ref().clone());
            }
        }
        let shared = {
            let mut pending = self.pending.lock();
            match pending.get(&key) {
                Some(existing) => existing.clone(),
                None => {
                    let this = self.clone();
                    let task_key = key.clone();
                    let generation = self.generation.load(Ordering::SeqCst);
                    let handle = tokio::spawn(async move {
                        let current =
                            |this: &Self| this.generation.load(Ordering::SeqCst) == generation;
                        let result = match work.await {
                            Ok(value) if !current(&this) => Ok(value),
                            Ok(value) => {
                                let bytes = json_size(&value);
                                let shared = Arc::new(value);
                                this.cache.lock().insert(
                                    task_key.clone(),
                                    this.now_ms(),
                                    shared.clone(),
                                    bytes,
                                );
                                Ok(shared.as_ref().clone())
                            }
                            Err(error) => match old {
                                Some((_, value)) => Ok(stale(value.as_ref().clone())),
                                None => Err(error),
                            },
                        };
                        if current(&this) {
                            this.pending.lock().remove(&task_key);
                        }
                        result
                    });

                    let (owner, owner_key) = (self.clone(), key.clone());
                    let future: Fut = async move {
                        handle.await.unwrap_or_else(|_| {
                            if owner.generation.load(Ordering::SeqCst) == generation {
                                owner.pending.lock().remove(&owner_key);
                            }
                            Err(Failure::new(500, "Discovery stopped."))
                        })
                    }
                    .boxed();
                    let shared = future.shared();
                    pending.insert(key, shared.clone());
                    shared
                }
            }
        };
        shared.await
    }

    async fn get(
        self: &Arc<Self>,
        endpoint: &str,
        params: Map<String, Value>,
        ttl: i64,
    ) -> Result<Value, Failure> {
        self.get_mode(endpoint, params, ttl, false).await
    }

    async fn get_mode(
        self: &Arc<Self>,
        endpoint: &str,
        params: Map<String, Value>,
        ttl: i64,
        wait_fresh: bool,
    ) -> Result<Value, Failure> {
        let key = tmdb_cache_key(endpoint, &params);
        let disk = self
            .disk
            .clone()
            .filter(|_| disk::metadata_key(endpoint, &params));
        let generation = self.generation.load(Ordering::SeqCst);
        if let Some(disk) = &disk {
            let resident = self.cache.lock().get(&key).is_some();
            if !resident {
                if let Some(saved) = disk.metadata(key.clone()).await {
                    let expected = endpoint
                        .rsplit('/')
                        .next()
                        .and_then(|s| s.parse::<u64>().ok());
                    if saved.value["id"].as_u64() == expected {
                        let value = compact_details(endpoint, saved.value);
                        let bytes = json_size(&value);
                        let mut cache = self.cache.lock();
                        if self.generation.load(Ordering::SeqCst) == generation
                            && cache.get(&key).is_none()
                        {
                            cache.insert(key.clone(), saved.at, Arc::new(value), bytes);
                        }
                    }
                }
            }
        }

        let (request, endpoint_owned, query) = (
            self.request.clone(),
            endpoint.to_string(),
            tmdb::with_language(&params),
        );
        let appended = params.contains_key("append_to_response");
        let (owner, write_key, generation) = (
            self.clone(),
            key.clone(),
            self.generation.load(Ordering::SeqCst),
        );
        let write_disk = disk.clone();
        let work = async move {
            match request(endpoint_owned.clone(), query).await {
                Ok(value) if !value.is_null() => {
                    if endpoint_owned.starts_with("/collection/")
                        && (value["id"].as_i64().map(|id| id.to_string()).as_deref()
                            != endpoint_owned.rsplit('/').next()
                            || !value["parts"].is_array())
                    {
                        return Err(Failure::new(
                            502,
                            "TMDB sent invalid series data. Try again.",
                        ));
                    }
                    let value = if appended {
                        compact_details(&endpoint_owned, value)
                    } else {
                        value
                    };
                    if owner.generation.load(Ordering::SeqCst) == generation {
                        if let Some(disk) = write_disk {
                            disk.save_metadata(write_key, &value, owner.now_ms()).await;
                        }
                    }
                    Ok(value)
                }
                Ok(_) => Err(Failure::new(
                    503,
                    "TMDB sent an answer TBot could not read. Try again.",
                )),
                Err(error) => Err(error),
            }
        }
        .boxed();
        if disk.is_some() && !wait_fresh {
            let old = self.cache.lock().get(&key);
            if let Some((at, value)) = old {
                if at > self.now_ms() || self.now_ms().saturating_sub(at) >= ttl {
                    let owner = self.clone();
                    tokio::spawn(async move {
                        let _ = owner.cached(key, ttl, work).await;
                    });
                    let mut value = stale(value.as_ref().clone());
                    value["cacheRefreshing"] = json!(true);
                    return Ok(value);
                }
            }
        }
        self.cached(key, ttl, work).await
    }

    fn clean(&self, items: Option<&Value>, kind: &str) -> Vec<Title> {
        let date = self.today();
        items
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| normalize(item, kind, &date))
            .collect()
    }

    async fn list(
        self: &Arc<Self>,
        endpoint: &str,
        kind: &str,
        page: i64,
        extra: &Map<String, Value>,
    ) -> Result<Value, Failure> {
        let mut query = extra.clone();
        query.insert("page".into(), json!(page));
        let data = self.get(endpoint, query, MINUTES_15).await?;
        Ok(json!({
            "items": titles(&self.clean(data.get("results"), kind)),
            "hasMore": has_more_pages(&data, page),
            "stale": truthy(data.get("stale")),
        }))
    }

    fn check_feed(media: &str, page: f64) -> Result<i64, Failure> {
        if !MEDIA.contains(&media)
            || !page.is_finite()
            || page != page.trunc()
            || !(1.0..=450.0).contains(&page)
        {
            return Err(Failure::new(400, "Invalid Discovery feed."));
        }
        Ok(page as i64)
    }

    pub fn like(&self, kind: &str, id: f64, value: Option<&Value>) -> Result<Value, Failure> {
        let id = check_title(kind, id, "Invalid title.")?;
        let title = match value {
            Some(value) => {
                let mut raw = value.as_object().cloned().unwrap_or_default();
                raw.insert("id".into(), json!(id));
                raw.insert("mediaType".into(), json!(kind));
                match normalize_watchlist(&Value::Object(raw), kind, &self.today()) {
                    Some(title) => Some(title),
                    None => {
                        return Err(Failure::new(400, "A valid movie or TV title is required."))
                    }
                }
            }
            None => None,
        };
        let likes = self.store.set(kind, id, title)?;
        self.revision.fetch_add(1, Ordering::SeqCst);
        if value.is_none() {
            self.forget_watched(&format!("{kind}:{id}"));
        }
        Ok(json!({ "likes": titles(&self.watchlist(likes)) }))
    }

    pub async fn like_blocking(
        self: &Arc<Self>,
        kind: String,
        id: f64,
        value: Option<Value>,
    ) -> Result<Value, Failure> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.like(&kind, id, value.as_ref()))
            .await
            .unwrap_or_else(|_| Err(Failure::new(500, "Your like could not be saved.")))
    }

    pub fn likes(&self) -> Result<Value, Failure> {
        let ratings = self.checked_ratings();
        let mut likes = self.watchlist(self.store.list()?);
        for title in likes.iter_mut() {
            if let Some(rating) = ratings.get(&key_of(title)) {
                title.insert("rating".into(), num(*rating));
            }
        }
        Ok(json!({ "likes": titles(&likes) }))
    }

    fn watchlist(&self, likes: Vec<Title>) -> Vec<Title> {
        likes
            .into_iter()
            .filter_map(|saved| {
                let mut title = normalize_watchlist(
                    &Value::Object(saved.clone()),
                    s(&saved, "mediaType"),
                    &self.today(),
                )?;

                title.insert(
                    "likedAt".into(),
                    saved.get("likedAt").cloned().unwrap_or(Value::Null),
                );
                Some(title)
            })
            .collect()
    }
}
