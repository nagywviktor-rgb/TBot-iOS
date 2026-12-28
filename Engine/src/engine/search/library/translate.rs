use crate::engine::search::util::now_ms;
use crate::engine::Shared;
use crate::log::log;
use crate::re;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const TRANSLATE_MISS_TTL_MS: i64 = 5 * 60 * 1000;

#[derive(Default)]
struct Caches {
    zh: HashMap<String, String>,
    en: HashMap<String, String>,
    source: HashMap<String, String>,
    year: HashMap<String, i64>,

    miss: HashMap<(String, String), i64>,
    freeze: HashSet<String>,
}

static CACHES: Lazy<Mutex<Caches>> = Lazy::new(|| Mutex::new(Caches::default()));

fn recently_missed(token: &str, query: &str) -> bool {
    let key = (token.to_string(), query.to_string());
    let mut caches = CACHES.lock();
    match caches.miss.get(&key).copied() {
        None => false,
        Some(at) if now_ms() - at > TRANSLATE_MISS_TTL_MS => {
            caches.miss.remove(&key);
            false
        }
        Some(_) => true,
    }
}

fn mark_missed(token: &str, query: &str) {
    if !query.is_empty() && !warming() {
        CACHES
            .lock()
            .miss
            .insert((token.to_string(), query.to_string()), now_ms());
    }
}

fn warming() -> bool {
    crate::engine::breaker::warming()
}

static WARM_IN_FLIGHT: Lazy<Mutex<HashMap<String, tokio::sync::watch::Receiver<()>>>> =
    Lazy::new(Default::default);

pub async fn warm(engine: &Shared, query: &str, to_english: bool) {
    struct Landed(String);
    impl Drop for Landed {
        fn drop(&mut self) {
            WARM_IN_FLIGHT.lock().remove(&self.0);
        }
    }
    let key = query.to_lowercase();
    let (_done, flight) = tokio::sync::watch::channel(());
    {
        let mut flights = WARM_IN_FLIGHT.lock();
        if flights.contains_key(&key) {
            return;
        }
        flights.insert(key.clone(), flight);
    }

    let _landed = Landed(key);
    crate::engine::breaker::warm_up(async {
        if to_english {
            english_translation(engine, query).await;
        } else {
            chinese_translation(engine, query).await;
        }
    })
    .await;
}

pub async fn warm_finished(query: &str) {
    let flight = WARM_IN_FLIGHT.lock().get(&query.to_lowercase()).cloned();
    if let Some(mut flight) = flight {
        let _ = flight.changed().await;
    }
}

pub fn freeze_network(key: Option<&str>) {
    CACHES
        .lock()
        .freeze
        .insert(key.unwrap_or("search").to_string());
}

pub fn unfreeze_network(key: Option<&str>) {
    let mut caches = CACHES.lock();
    match key {
        Some(key) => {
            caches.freeze.remove(key);
        }
        None => caches.freeze.clear(),
    }
}

pub fn network_is_frozen() -> bool {
    !CACHES.lock().freeze.is_empty()
}

pub fn translation_source(query: &str) -> Option<String> {
    if query.is_empty() {
        return None;
    }
    CACHES.lock().source.get(&query.to_lowercase()).cloned()
}

pub fn translation_year(query: &str) -> Option<i64> {
    if query.is_empty() {
        return None;
    }
    CACHES.lock().year.get(&query.to_lowercase()).copied()
}

use crate::engine::breaker::tmdb as tmdb_breaker;
pub use tmdb_breaker::Kind as FailureKind;

pub fn classify(error: &reqwest::Error) -> Option<FailureKind> {
    tmdb_breaker::classify(error)
}

pub fn breaker_open() -> bool {
    tmdb_breaker::is_open()
}

pub fn tmdb_online() -> bool {
    tmdb_breaker::online()
}

pub fn mark_failed(kind: Option<FailureKind>) -> bool {
    tmdb_breaker::failed(kind)
}

pub fn mark_success() {
    tmdb_breaker::succeeded()
}

pub fn translation_available(engine: &Shared) -> bool {
    !crate::engine::credentials::tmdb_read_token(engine).is_empty() && !breaker_open()
}

fn cjk_detect(text: &str) -> bool {
    re!(r"[一-鿿぀-ヿ가-힯]").is_match(text)
}

fn strip_cjk_genre_terms(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for m in re!(r"美剧|日剧|韩剧|英剧|泰剧|国产剧|港剧|台剧|新剧|海外剧|动画剧集").find_iter(text)
    {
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
    let s = re!(r"\([^)]*\)").replace_all(query, " ");
    let s = re!(r"\[[^\]]*\]").replace_all(&s, " ");
    let s = re!(r"\u{3010}[^\u{3011}]*\u{3011}").replace_all(&s, " ");
    let s = re!(
        r"(?i)(?-u:\b)(season\s*[0-9]+|s[0-9]+e[0-9]+|s[0-9]+|ep[0-9]+|episode\s*[0-9]+)(?-u:\b)"
    )
    .replace_all(&s, " ");
    let s = re!(r"第[0-9一二三四五六七八九十百]+[季期集]").replace_all(&s, " ");
    let s = re!(r"[全共][0-9一二三四五六七八九十百]+集").replace_all(&s, " ");
    let s = re!(r"[0-9一二三四五六七八九十百]+集全").replace_all(&s, " ");
    let s = re!(r"更新至[0-9一二三四五六七八九十百]+集").replace_all(&s, " ");
    let s = strip_cjk_genre_terms(&s);
    let s = re!(r"(?i)(?-u:\b)(4k|2160p|1080p|720p|480p|remux|bluray|blu-ray|web-dl|webrip|hdrip|hdtv|x264|x265|h264|h265|hevc|ddp5\.1|ddp|atmos|hdr|dv|dovi)(?-u:\b)").replace_all(&s, " ");
    let s = re!(r"[:.\-]").replace_all(&s, " ");
    crate::engine::search::util::squash(&s)
}

pub fn normalize_title_for_compare(value: &str) -> String {
    re!(r"[^a-z0-9\u{3400}-\u{9fff}\u{3040}-\u{30ff}\u{ac00}-\u{d7af}]+")
        .replace_all(&value.to_lowercase(), " ")
        .trim()
        .to_string()
}

pub fn sequel_numbers(text: &str) -> HashSet<i64> {
    let normalized: String = text
        .chars()
        .map(|c| {
            if ('０'..='９').contains(&c) {
                char::from_digit(c as u32 - '０' as u32, 10).unwrap_or(c)
            } else {
                c
            }
        })
        .collect();
    let without_years = re!(r"[0-9]{4}").replace_all(&normalized, " ");
    let mut found = HashSet::new();

    let chars: Vec<char> = without_years.chars().collect();
    let digit = |k: usize| chars.get(k).is_some_and(|c| c.is_ascii_digit());
    let mut p = 0;
    'scan: while p <= chars.len() {
        let from = p;
        for k in from..chars.len() {
            let start = if k == 0 && digit(0) {
                Some(0)
            } else if !digit(k) && digit(k + 1) {
                Some(k + 1)
            } else {
                None
            };
            let Some(s) = start else { continue };
            for len in [2usize, 1] {
                if (s..s + len).all(digit) && !digit(s + len) {
                    let value: i64 = chars[s..s + len]
                        .iter()
                        .collect::<String>()
                        .parse()
                        .unwrap_or(0);
                    if (2..=20).contains(&value) {
                        found.insert(value);
                    }
                    p = (s + len + 1).min(chars.len() + 1);
                    continue 'scan;
                }
            }
        }
        break;
    }
    for m in crate::fre!(r"(?:^|[^A-Za-z])(II|III|IV|VI|VII|VIII|IX|X)(?=[^A-Za-z]|$)")
        .captures_iter(&normalized)
        .flatten()
    {
        let n = match m.get(1).map(|g| g.as_str()) {
            Some("II") => 2,
            Some("III") => 3,
            Some("IV") => 4,
            Some("VI") => 6,
            Some("VII") => 7,
            Some("VIII") => 8,
            Some("IX") => 9,
            Some("X") => 10,
            _ => continue,
        };
        found.insert(n);
    }
    found
}

pub fn pick_best_translation_result<'a>(
    results: &'a [Value],
    cleaned_query: &str,
) -> Option<&'a Value> {
    let list: Vec<&Value> = results
        .iter()
        .filter(|i| {
            matches!(
                i.get("media_type").and_then(Value::as_str),
                Some("movie") | Some("tv")
            )
        })
        .collect();
    let needle = normalize_title_for_compare(cleaned_query);
    let query_numbers = sequel_numbers(cleaned_query);
    let mut best = None;
    let mut best_score = f64::NEG_INFINITY;
    for item in list {
        let text = |a: &str, b: &str| {
            item.get(a)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| item.get(b).and_then(Value::as_str))
                .unwrap_or("")
                .to_string()
        };
        let localized = text("title", "name");
        let original = text("original_title", "original_name");
        let mut score = 0.0;
        if !needle.is_empty()
            && (normalize_title_for_compare(&original) == needle
                || normalize_title_for_compare(&localized) == needle)
        {
            score += 100.0;
        }
        if re!(r"[一-龥]").is_match(&localized) {
            score += 10.0;
        }
        let title_numbers = sequel_numbers(&localized);
        if query_numbers.is_empty() {
            if !title_numbers.is_empty() {
                score -= 40.0;
            }
        } else if query_numbers.iter().any(|n| title_numbers.contains(n)) {
            score += 30.0;
        } else if title_numbers.is_empty() {
            score -= 10.0;
        }
        let votes = item
            .get("vote_count")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        score += (1.0 + votes.max(0.0)).log10().min(5.0);
        if score > best_score {
            best_score = score;
            best = Some(item);
        }
    }
    best
}

enum Fetch {
    Ok(Value),
    Failed(Option<FailureKind>, String),
}

fn api_root(engine: &Shared) -> String {
    let _ = engine;
    #[cfg(any())]
    if let Some(root) = engine.ext(ApiRootOverride::default).0.lock().clone() {
        return root;
    }
    crate::engine::tmdb::API.to_string()
}

async fn tmdb_search(
    engine: &Shared,
    token: &str,
    query: &str,
    language: &str,
    timeout_ms: u64,
) -> Fetch {
    let url = format!("{}/search/multi", api_root(engine));
    tmdb_fetch(
        engine,
        token,
        &url,
        &[
            ("query", query),
            ("language", language),
            ("include_adult", "true"),
        ],
        timeout_ms,
    )
    .await
}

async fn tmdb_fetch(
    engine: &Shared,
    token: &str,
    url: &str,
    params: &[(&str, &str)],
    timeout_ms: u64,
) -> Fetch {
    let Ok(parsed) = url::Url::parse_with_params(url, params) else {
        return Fetch::Failed(None, "invalid url".into());
    };
    let client = match engine.net.client(&parsed, None).await {
        Ok(client) => client,
        Err(message) => return Fetch::Failed(Some(FailureKind::Hard), message),
    };
    let timeout = Duration::from_millis(timeout_ms);
    let response = match client
        .get(parsed)
        .bearer_auth(token)
        .timeout(timeout)
        .build()
    {
        Ok(request) => {
            crate::engine::search::http::execute_with_handshake_retry(&client, request, timeout)
                .await
        }
        Err(error) => Err(error),
    };
    match response.and_then(|r| r.error_for_status()) {
        Ok(response) => match response.json::<Value>().await {
            Ok(value) => Fetch::Ok(value),
            Err(error) => Fetch::Failed(classify(&error), error.to_string()),
        },
        Err(error) => Fetch::Failed(classify(&error), error.to_string()),
    }
}

fn results_of(value: &Value) -> Vec<Value> {
    value
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

pub async fn chinese_translation(engine: &Shared, query: &str) -> Option<String> {
    if query.chars().count() < 2 || cjk_detect(query) {
        return None;
    }
    let lower = query.to_lowercase();
    if let Some(hit) = CACHES.lock().zh.get(&lower).cloned() {
        return Some(hit);
    }
    let cleaned = clean_query_for_tmdb(query);
    if cleaned.chars().count() < 2 {
        return None;
    }
    let lower_cleaned = cleaned.to_lowercase();
    {
        let mut c = CACHES.lock();
        if let Some(hit) = c.zh.get(&lower_cleaned).cloned() {
            c.zh.insert(lower.clone(), hit.clone());
            if let Some(source) = c.source.get(&lower_cleaned).cloned() {
                c.source.insert(lower.clone(), source);
            }
            if let Some(year) = c.year.get(&lower_cleaned).copied() {
                c.year.insert(lower, year);
            }
            return Some(hit);
        }
    }
    let token = lookup_token(engine, &lower_cleaned)?;
    match tmdb_search(engine, &token, &cleaned, "zh-CN", 4000).await {
        Fetch::Ok(data) => {
            mark_success();
            let results = results_of(&data);
            if let Some(best) = pick_best_translation_result(&results, &cleaned) {
                let zh = title_or_name(best);
                let year_text = best
                    .get("release_date")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| best.get("first_air_date").and_then(Value::as_str))
                    .unwrap_or("");
                let year = crate::engine::search::util::parse_int(
                    &year_text.chars().take(4).collect::<String>(),
                );
                if !zh.is_empty()
                    && re!(r"[\u{4e00}-\u{9fa5}]").is_match(&zh)
                    && zh.to_lowercase() != lower_cleaned
                {
                    log(format!(
                        "[Database] TMDb Translation: English→Chinese \"{cleaned}\" -> \"{zh}\""
                    ));
                    let mut c = CACHES.lock();
                    c.zh.insert(lower_cleaned.clone(), zh.clone());
                    c.zh.insert(lower.clone(), zh.clone());
                    c.source.insert(lower.clone(), "tmdb".into());
                    c.source.insert(lower_cleaned.clone(), "tmdb".into());
                    if let Some(year) = year.filter(|y| *y != 0) {
                        c.year.insert(lower, year);
                        c.year.insert(lower_cleaned, year);
                    }
                    return Some(zh);
                }
            }
            mark_missed(&token, &lower_cleaned);
            None
        }
        Fetch::Failed(kind, message) => {
            lookup_failed(kind, &token, &lower_cleaned, "en->zh", &message);
            None
        }
    }
}

fn lookup_token(engine: &Shared, lower_cleaned: &str) -> Option<String> {
    if network_is_frozen() && !warming() {
        return None;
    }
    let token = crate::engine::credentials::tmdb_read_token(engine);
    if token.is_empty() {
        log("TMDb translation failed: TMDb API read token is missing or not configured.");
        return None;
    }
    if recently_missed(&token, lower_cleaned) {
        return None;
    }
    tmdb_online().then_some(token)
}

fn lookup_failed(
    kind: Option<FailureKind>,
    token: &str,
    lower_cleaned: &str,
    direction: &str,
    message: &str,
) {
    mark_failed(kind);
    mark_missed(token, lower_cleaned);
    log(format!(
        "[Database] TMDb {direction} translation error: {message}"
    ));
}

fn title_or_name(item: &Value) -> String {
    item.get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| item.get("name").and_then(Value::as_str))
        .unwrap_or("")
        .to_string()
}

fn remember_en(cache_key: &str, lower_cleaned: &str, value: &str) {
    let mut c = CACHES.lock();
    c.en.insert(lower_cleaned.to_string(), value.to_string());
    c.en.insert(cache_key.to_string(), value.to_string());
    c.source.insert(cache_key.to_lowercase(), "tmdb".into());
    c.source.insert(lower_cleaned.to_string(), "tmdb".into());
}

pub async fn english_translation(engine: &Shared, query: &str) -> Option<String> {
    if query.chars().count() < 2 || !cjk_detect(query) {
        return None;
    }
    let cache_key = query.to_string();
    let cached = CACHES.lock().en.get(&cache_key).cloned();
    if let Some(hit) = cached {
        return Some(hit);
    }
    let cleaned = clean_query_for_tmdb(query);
    if cleaned.chars().count() < 2 {
        return None;
    }
    let lower_cleaned = cleaned.to_lowercase();
    {
        let mut c = CACHES.lock();
        if let Some(hit) = c.en.get(&lower_cleaned).cloned() {
            c.en.insert(cache_key.clone(), hit.clone());
            let lower_key = cache_key.to_lowercase();
            if let Some(source) = c.source.get(&lower_cleaned).cloned() {
                c.source.insert(lower_key.clone(), source);
            }
            if let Some(year) = c.year.get(&lower_cleaned).copied() {
                c.year.insert(lower_key, year);
            }
            return Some(hit);
        }
    }
    let token = lookup_token(engine, &lower_cleaned)?;
    let data = match tmdb_search(engine, &token, &cleaned, "zh-CN", 4000).await {
        Fetch::Ok(data) => data,
        Fetch::Failed(kind, message) => {
            lookup_failed(kind, &token, &lower_cleaned, "zh->en", &message);
            return None;
        }
    };
    mark_success();
    let results: Vec<Value> = results_of(&data)
        .into_iter()
        .filter(|i| {
            matches!(
                i.get("media_type").and_then(Value::as_str),
                Some("movie") | Some("tv")
            )
        })
        .collect();
    let best = results
        .iter()
        .find(|i| title_or_name(i).trim() == cleaned.trim())
        .or_else(|| results.first())
        .cloned();
    if let Some(best) = best {
        let original = best
            .get("original_title")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| best.get("original_name").and_then(Value::as_str))
            .unwrap_or("");
        if !original.is_empty() && re!(r"^[a-zA-Z0-9\s:.\-]+$").is_match(original) {
            let value = original.trim().to_string();
            log(format!("[Database] TMDb Translation (orig): Chinese→English \"{cleaned}\" -> \"{original}\""));
            remember_en(&cache_key, &lower_cleaned, &value);
            return Some(value);
        }

        match tmdb_search(engine, &token, &cleaned, "en-US", 4000).await {
            Fetch::Ok(en) => {
                let matched = results_of(&en).into_iter().find(|i| {
                    i.get("id") == best.get("id") && i.get("media_type") == best.get("media_type")
                });
                if let Some(matched) = matched {
                    let en_title = title_or_name(&matched);
                    if !en_title.is_empty() && re!(r"[a-zA-Z]").is_match(&en_title) {
                        log(format!("[Database] TMDb Translation (search-en): Chinese→English \"{cleaned}\" -> \"{en_title}\""));
                        let value = en_title.trim().to_string();
                        remember_en(&cache_key, &lower_cleaned, &value);
                        return Some(value);
                    }
                }
            }
            Fetch::Failed(kind, message) => {
                lookup_failed(kind, &token, &lower_cleaned, "zh->en", &message);
                return None;
            }
        }

        let media = best
            .get("media_type")
            .and_then(Value::as_str)
            .unwrap_or("movie");
        let id = best
            .get("id")
            .map(|v| crate::engine::search::util::js_string(Some(v)))
            .unwrap_or_default();
        match tmdb_fetch(
            engine,
            &token,
            &format!("{}/{media}/{id}", api_root(engine)),
            &[("language", "en-US")],
            3000,
        )
        .await
        {
            Fetch::Ok(detail) => {
                let en_title = title_or_name(&detail);
                if !en_title.is_empty() && re!(r"[a-zA-Z]").is_match(&en_title) {
                    log(format!("[Database] TMDb Translation (detail-en): Chinese→English \"{cleaned}\" -> \"{en_title}\""));
                    let value = en_title.trim().to_string();
                    remember_en(&cache_key, &lower_cleaned, &value);
                    return Some(value);
                }
            }
            Fetch::Failed(kind, _) => {
                mark_failed(kind);
            }
        }
    }
    mark_missed(&token, &lower_cleaned);
    None
}
