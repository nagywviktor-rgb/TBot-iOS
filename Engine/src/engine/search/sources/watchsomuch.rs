use super::indexers::{
    cached_detail, count, get_page, resolve_detail, selector, text, text_of, Context, TTL,
};
use super::runtime::{
    blocking, cancellation, map_limit, normalize_row, now, row_of, spread, AdapterOpts, Transport,
};
use crate::engine::net::Route;
use crate::engine::search::http::Req;
use crate::engine::search::task::{guarded, CrawlError, CrawlResult, Signal};
use crate::engine::search::util::{js_string, str_or_empty, strip_marks, Row};
use crate::engine::search::Log;
use crate::engine::Shared;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use scraper::{Html, Selector};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const SOURCE: &str = "WatchSoMuch";
pub const BASE: &str = "https://watchsomuch.to";

const KEEP_MIN: i64 = TTL;
const KEEP_MAX: i64 = 24 * 60 * 60 * 1000;
const MEMORY_TTL: i64 = TTL;
const STORE_VERSION: u64 = 1;

#[derive(Clone)]
struct Segment {
    movies: Arc<Vec<Movie>>,
    fetched: i64,
    expires: i64,
    recent_since: Option<i64>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved<S> {
    version: u64,
    fetched: i64,
    expires: i64,
    recent_since: Option<i64>,
    movies: Vec<(i64, S, S, bool)>,
}

fn read_segment(file: &Path) -> Option<Segment> {
    let saved: Saved<String> = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    if saved.version != STORE_VERSION {
        return None;
    }
    let movies = saved
        .movies
        .into_iter()
        .map(|(id, title, search_text, tv)| Movie {
            id,
            title,
            category: if tv { "TV Shows" } else { "Movies" }.into(),
            search_text,
        });
    Some(Segment {
        movies: Arc::new(movies.collect()),
        fetched: saved.fetched,
        expires: saved.expires,
        recent_since: saved.recent_since,
    })
}

fn write_segment(file: &Path, segment: &Segment) -> std::io::Result<()> {
    let movies = segment
        .movies
        .iter()
        .map(|m| {
            (
                m.id,
                m.title.as_str(),
                m.search_text.as_str(),
                m.category == "TV Shows",
            )
        })
        .collect();
    let saved = Saved {
        version: STORE_VERSION,
        fetched: segment.fetched,
        expires: segment.expires,
        recent_since: segment.recent_since,
        movies,
    };
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }

    let partial = file.with_extension("json.partial");
    std::fs::write(&partial, serde_json::to_vec(&saved)?)?;
    std::fs::rename(&partial, file)
}

struct Catalogue {
    dir: PathBuf,
    memory: Mutex<HashMap<i32, (Segment, i64)>>,
    cleanup_pending: AtomicBool,
    downloads: [tokio::sync::Mutex<()>; 3],
}

impl Catalogue {
    fn of(engine: &Shared) -> Arc<Catalogue> {
        engine.ext(|| Catalogue {
            dir: engine.paths.data.join("cache").join("watchsomuch"),
            memory: Mutex::new(HashMap::new()),
            cleanup_pending: AtomicBool::new(false),
            downloads: Default::default(),
        })
    }

    fn file(&self, segment: i32) -> PathBuf {
        self.dir.join(format!("segment-{segment}.json"))
    }

    async fn copy(self: &Arc<Self>, segment: i32) -> Option<Segment> {
        if let Some((copy, used)) = self.memory.lock().get_mut(&segment) {
            *used = now();
            return Some(copy.clone());
        }
        let file = self.file(segment);
        let copy = blocking(move || Ok(read_segment(&file)))
            .await
            .ok()
            .flatten()?;
        self.remember(segment, copy.clone());
        Some(copy)
    }

    fn remember(self: &Arc<Self>, segment: i32, copy: Segment) {
        let mut memory = self.memory.lock();
        memory.insert(segment, (copy, now()));
        if self.cleanup_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(MEMORY_TTL as u64 + 1_000))
                    .await;
                let Some(catalogue) = weak.upgrade() else {
                    return;
                };
                let mut memory = catalogue.memory.lock();
                let current = now();
                memory.retain(|_, (_, used)| *used + MEMORY_TTL > current);
                if memory.is_empty() {
                    catalogue.cleanup_pending.store(false, Ordering::SeqCst);
                    return;
                }
            }
        });
    }

    async fn save(self: &Arc<Self>, segment: i32, copy: Segment) {
        self.remember(segment, copy.clone());
        let file = self.file(segment);
        let written = blocking(move || {
            write_segment(&file, &copy).map_err(|e| CrawlError::new(e.to_string()))
        })
        .await;
        if let Err(error) = written {
            crate::log::log(format!(
                "[{SOURCE}] Could not save catalogue segment {segment}: {}",
                error.message
            ));
        }
    }

    async fn segment(
        self: &Arc<Self>,
        transport: &Transport,
        signal: Option<&Signal>,
        n: i32,
        recent: &RecentSince,
    ) -> CrawlResult<Segment> {
        if let Some(copy) = self.copy(n).await {
            if copy.expires > now() {
                return Ok(copy);
            }
            let since = if n == 0 {
                None
            } else {
                guarded(signal, async { Ok(recent.wait().await) }).await?
            };
            if since.is_some_and(|since| copy.fetched >= since) {
                return Ok(copy);
            }
        }
        let _turn = guarded(signal, async {
            Ok(self.downloads[n as usize].lock().await)
        })
        .await?;

        if let Some(copy) = self.copy(n).await.filter(|copy| copy.expires > now()) {
            return Ok(copy);
        }
        let copy = download(transport, signal, n).await?;

        crate::engine::search::task::note_fetch_progress();
        self.save(n, copy.clone()).await;
        Ok(copy)
    }
}

struct RecentSince(tokio::sync::watch::Sender<Option<Option<i64>>>);

impl RecentSince {
    fn new() -> Self {
        RecentSince(tokio::sync::watch::channel(None).0)
    }
    fn set(&self, since: Option<i64>) {
        self.0.send_replace(Some(since));
    }
    async fn wait(&self) -> Option<i64> {
        let mut seen = self.0.subscribe();
        let since = seen.wait_for(Option::is_some).await.ok()?.flatten();
        since
    }
}

fn expires_at(headers: &http::HeaderMap, fetched: i64) -> i64 {
    let expires = headers
        .get(http::header::EXPIRES)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| httpdate::parse_http_date(value.trim()).ok())
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since| since.as_millis().min(i64::MAX as u128) as i64);
    fetched
        + expires.map_or(KEEP_MIN, |at| {
            at.saturating_sub(fetched).clamp(KEEP_MIN, KEEP_MAX)
        })
}

fn recent_data_max_date(script: &str) -> Option<i64> {
    let m =
        crate::re!(r#"MovieData\.recentDataMaxDate\s*=\s*new\s+Date\(\s*['"]([^'"]+)['"]\s*\)"#)
            .captures(script)?;
    chrono::DateTime::parse_from_rfc3339(&m[1])
        .ok()
        .map(|at| at.timestamp_millis())
}

async fn download(transport: &Transport, signal: Option<&Signal>, n: i32) -> CrawlResult<Segment> {
    let request = Req::get(format!("{BASE}/Includes/MovieData.aspx?t={n}"))
        .text()
        .timeout(30_000)
        .header("Accept", "*/*")
        .route(Route::Proxy);
    let (script, headers) = get_page(transport, request, signal).await?;
    let fetched = now();
    let recent_since = if n == 0 {
        recent_data_max_date(&script)
    } else {
        None
    };
    let movies = parse_catalog_blocking(script).await?;
    Ok(Segment {
        movies: Arc::new(movies),
        fetched,
        expires: expires_at(&headers, fetched),
        recent_since,
    })
}

pub fn parse_pending(value: &str) -> Option<(String, String)> {
    let m =
        crate::re!(r"^pending:watchsomuch:([1-9][0-9]{0,9}):([1-9][0-9]{0,9})$").captures(value)?;
    Some((m[1].to_string(), m[2].to_string()))
}

pub fn pending_link(movie_id: &str, torrent_id: &str) -> CrawlResult<String> {
    let link = format!("pending:watchsomuch:{movie_id}:{torrent_id}");
    if parse_pending(&link).is_none() {
        return Err(CrawlError::new("Invalid WatchSoMuch release reference"));
    }
    Ok(link)
}

#[derive(Clone, Debug)]
pub struct Movie {
    pub id: i64,
    pub title: String,
    pub category: String,
    pub search_text: String,
}

#[allow(clippy::result_large_err)]
async fn parse_catalog_blocking(script: String) -> CrawlResult<Vec<Movie>> {
    blocking(move || parse_catalog(&script)).await
}

fn safe_integer(value: &Value) -> Option<i64> {
    let f = value.as_f64()?;
    (f.fract() == 0.0 && f.abs() <= 9007199254740991.0).then_some(f as i64)
}

pub fn parse_catalog(script: &str) -> CrawlResult<Vec<Movie>> {
    let marker = crate::re!(r"MovieData\.TempData\s*=\s*").find(script);
    let start = match marker {
        Some(m) if script[m.end()..].starts_with('[') => m.end(),
        _ => return Err(CrawlError::new("Unrecognized WatchSoMuch catalogue")),
    };
    let (mut depth, mut quoted, mut escaped) = (0i64, false, false);
    let mut prev = '\0';
    let mut out = String::new();

    let mut i = start;
    while let Some(ch) = script[i..].chars().next() {
        let after = i + ch.len_utf8();
        if quoted {
            let next = script[after..].chars().next();

            if let Some(n) =
                next.filter(|n| !escaped && ch == '\\' && !"\"\\/bfnrtuxv0\r\n".contains(*n))
            {
                out.push(n);
                i = after + n.len_utf8();
                continue;
            }
            if !escaped && ch == '\\' && next == Some('x') {
                let hex: String = script[after + 1..].chars().take(2).collect();
                if hex.len() == 2 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                    out.push_str(&format!("\\u00{hex}"));

                    i += 4;
                    continue;
                }
            }
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                quoted = false;
                prev = '"';
            }
            i = after;
            continue;
        }
        if ch == '"' {
            quoted = true;
            out.push(ch);
            i = after;
            continue;
        }
        if ch == '[' {
            depth += 1;
        }
        if ch == ',' && (prev == ',' || prev == '[') {
            out.push_str("null");
        }
        if ch == ']' {
            if prev == ',' {
                let end = out.trim_end().len();
                out.truncate(end);
                if out.ends_with(',') {
                    out.pop();
                }
            }
            depth -= 1;
        }
        out.push(ch);
        if !ch.is_whitespace() {
            prev = ch;
        }
        if depth == 0 {
            return catalog_rows(&out).map_err(|e| {
                CrawlError::new(format!("Invalid WatchSoMuch catalogue data literal: {e}"))
            });
        }
        i = after;
    }
    Err(CrawlError::new("Truncated WatchSoMuch catalogue"))
}

fn catalog_rows(data: &str) -> serde_json::Result<Vec<Movie>> {
    struct Rows;
    impl<'de> serde::de::Visitor<'de> for Rows {
        type Value = Vec<Movie>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a WatchSoMuch catalogue array")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut movies = Vec::new();
            while let Some(row) = seq.next_element::<Value>()? {
                if let Some(movie) = catalog_movie(row) {
                    movies.push(movie);
                }
            }
            Ok(movies)
        }
    }

    let mut decoder = serde_json::Deserializer::from_str(data);
    let movies = serde::Deserializer::deserialize_seq(&mut decoder, Rows)?;
    decoder.end()?;
    Ok(movies)
}

fn catalog_movie(row: Value) -> Option<Movie> {
    let Value::Array(mut r) = row else {
        return None;
    };
    let id = safe_integer(r.first()?)?;
    let Value::String(title) = r.get_mut(1)?.take() else {
        return None;
    };
    let marker = str_or_empty(
        r.get(30)
            .filter(|v| crate::engine::search::util::truthy(v))
            .or(r.get(4)),
    );
    let tv = crate::re!(r"(?i)(?:S[0-9]+|E[0-9]+)").is_match(&marker)
        || r.get(28)
            .and_then(Value::as_f64)
            .is_some_and(|v| [2.0, 4.0, 8.0, 14.0].contains(&v));
    let aliases = r.get(2).and_then(Value::as_str).unwrap_or("");
    let search_text = keywords(&format!("{title} {aliases}")).join(" ");
    Some(Movie {
        id,
        title,
        category: if tv { "TV Shows" } else { "Movies" }.into(),
        search_text,
    })
}

pub fn keywords(value: &str) -> Vec<String> {
    let lower = strip_marks(value).to_lowercase();
    let without = crate::re!(
        r"(?i)(?-u:\b)s[0-9]+(?:e[0-9]+)?(?-u:\b)|(?-u:\b)season\s*[0-9]+|(?-u:\b)episode\s*[0-9]+"
    )
    .replace_all(&lower, " ");
    let spaced = crate::re!(r"[^\p{L}\p{N}]+").replace_all(&without, " ");
    let mut clean: Vec<String> = spaced.split_whitespace().map(str::to_string).collect();

    if clean.len() > 1
        && clean
            .last()
            .is_some_and(|w| crate::re!(r"^(?:19|20)[0-9]{2}$").is_match(w))
    {
        clean.pop();
    }
    clean
}

static RELEASES: Lazy<Selector> = Lazy::new(|| selector("#TorrentsList a.torrent[data-torrent]"));
static TITLE: Lazy<Selector> = Lazy::new(|| selector(".title"));
static SEEDS: Lazy<Selector> = Lazy::new(|| selector(".info .seed"));
static SIZE: Lazy<Selector> = Lazy::new(|| selector(".info .size"));

const MAX_TITLES: usize = 24;

fn rank_movie(movie: &Movie, terms: &[String], category: &str, year: Option<&str>) -> Option<u8> {
    if !category.is_empty() && category != movie.category {
        return None;
    }
    // A short Latin title is a word, never a substring of another word.
    // For CJK the source often has no spaces between words.
    if !terms.iter().all(|term| {
        if crate::engine::search::util::has_cjk(term) {
            movie.search_text.contains(term)
        } else {
            movie
                .search_text
                .split_whitespace()
                .any(|word| word == term)
        }
    }) {
        return None;
    }
    let exact = keywords(&movie.title) == terms;
    let release = crate::re!(r"\b(?:19|20)[0-9]{2}\b")
        .find_iter(&movie.title)
        .last()
        .map(|m| m.as_str());
    let year_rank = match (year, release) {
        (Some(want), Some(actual)) if want == actual => 2,
        (Some(_), Some(_)) => 0,
        _ => 1,
    };
    Some(if exact { 4 + year_rank } else { year_rank })
}

fn listing_document(html: &str) -> CrawlResult<Html> {
    let doc = Html::parse_document(html);
    if doc.select(&RELEASES).next().is_none()
        && !crate::re!(r"(?i)no torrents|no releases")
            .is_match(&doc.root_element().text().collect::<String>())
    {
        return Err(CrawlError::new("Unrecognized WatchSoMuch release listing"));
    }
    Ok(doc)
}

pub(super) fn validate_listing_body(html: &str) -> CrawlResult<()> {
    if super::runtime::is_challenge(html) {
        return Err(CrawlError::new("Site returned a verification challenge"));
    }
    listing_document(html).map(|_| ())
}

fn parse_releases_sync(
    html: &str,
    movie: &Movie,
    base: &str,
) -> CrawlResult<Vec<(Row, String, String)>> {
    let doc = listing_document(html)?;
    let base_url =
        url::Url::parse(base).map_err(|_| CrawlError::new(format!("Invalid URL: {base}")))?;
    let mut found: Vec<(Row, String, String)> = Vec::new();
    let mut ids = HashSet::new();
    for item in doc.select(&RELEASES) {
        let id = item.value().attr("data-torrent").unwrap_or("").to_string();
        let title = text(
            &item
                .value()
                .attr("data-title")
                .filter(|t| !t.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| item.select(&TITLE).map(|e| text_of(&e)).collect()),
        );
        if !crate::re!(r"^[0-9]+$").is_match(&id) || title.is_empty() || ids.contains(&id) {
            continue;
        }
        let peers: Vec<String> = item.select(&SEEDS).map(|e| text_of(&e)).collect();
        let peer = |i: usize| peers.get(i).cloned().unwrap_or_default();
        let href = item
            .value()
            .attr("href")
            .filter(|h| !h.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("/Movie/{}/Download-{id}", movie.id));
        let detail_url = base_url.join(&href).map(|u| u.to_string()).unwrap_or(href);
        let row = row_of(json!({
            "torrentId": id,
            "movieId": movie.id,
            "title": title,
            "category": movie.category,
            "size_text": text(&item.select(&SIZE).map(|e| text_of(&e)).collect::<String>()),
            "seeders": count(&peer(0)),
            "leechers": count(&peer(1)),
            "detail_url": detail_url,
            "imdb_id": format!("tt{:0>7}", movie.id),
        }));
        ids.insert(id);
        found.push((row, peer(0), peer(1)));
    }

    if found.is_empty() && doc.select(&RELEASES).next().is_some() {
        return Err(CrawlError::new("WatchSoMuch release rows were malformed.").code("TBOT_LAYOUT"));
    }
    Ok(found)
}

#[allow(clippy::result_large_err)]
pub async fn parse_releases(html: &str, movie: &Movie, base: &str) -> CrawlResult<Vec<Row>> {
    let (html, blocking_movie, base) = (html.to_owned(), movie.clone(), base.to_owned());
    let found = blocking(move || parse_releases_sync(&html, &blocking_movie, &base)).await?;
    let mut out = Vec::with_capacity(found.len());
    for (row, seeds, leeches) in found {
        let meta = super::knaben::source_meta(SOURCE, Value::String(seeds), Value::String(leeches))
            .await
            .unwrap_or(Value::Null);

        let mut ordered = Row::new();
        for (k, v) in row {
            if k == "detail_url" && !meta.is_null() {
                ordered.insert("resource_meta".into(), meta.clone());
            }
            ordered.insert(k, v);
        }
        out.push(ordered);
    }
    Ok(out)
}

async fn release_listing(
    c: &Context,
    movie: &Movie,
    base: &str,
    signal: Option<&Signal>,
) -> CrawlResult<String> {
    let endpoint = if movie.category == "TV Shows" {
        "ajTVTorrents.aspx"
    } else {
        "ajMovieTorrents.aspx"
    };
    let url = format!("{base}/Movies/{endpoint}?mid={}", movie.id);
    if movie.category != "TV Shows" {
        return c.get(&url, None).await;
    }
    Ok(get_page(
        c.transport(),
        Req::get(&url)
            .text()
            .timeout(15_000)
            .header("Accept", "*/*")
            .route(Route::Proxy),
        signal,
    )
    .await?
    .0)
}

fn details_url(base: &str, row: &Row) -> String {
    format!(
        "{base}/Movies/ajTorrentDetails.aspx?movie={}&key={}",
        js_string(row.get("movieId")),
        js_string(row.get("torrentId"))
    )
}

pub async fn fetch_watchsomuch_rows(
    engine: &Shared,
    keyword: &str,
    log: &Log,
    opts: &AdapterOpts,
) -> CrawlResult<Vec<Row>> {
    if text(keyword).is_empty() {
        return Ok(Vec::new());
    }
    let c = Context::new(engine, SOURCE, log, opts);
    let result = fetch_inner(engine, &c, keyword, opts).await;
    c.report();
    result
}

fn record_rate_limit(slot: &Mutex<Option<CrawlError>>, err: &CrawlError) {
    if crate::engine::search::scheduler::is_rate_limit_error(err) {
        slot.lock().get_or_insert_with(|| err.clone());
    }
}

async fn fetch_inner(
    engine: &Shared,
    c: &Context,
    keyword: &str,
    opts: &AdapterOpts,
) -> CrawlResult<Vec<Row>> {
    let signal = opts.signal.as_ref();
    let base = BASE.to_string();
    let identity = opts.identity.clone().unwrap_or(json!({}));
    let media = identity
        .get("mediaType")
        .and_then(Value::as_str)
        .unwrap_or("");
    let category = if ["Movies", "TV Shows"].contains(&opts.category.as_str()) {
        opts.category.clone()
    } else if media == "tv" {
        "TV Shows".into()
    } else if media == "movie" {
        "Movies".into()
    } else {
        String::new()
    };
    let imdb_source = match identity.get("imdbId") {
        Some(v) if crate::engine::search::util::truthy(v) => js_string(Some(v)),
        _ if crate::re!(r"(?i)^tt[0-9]{5,10}$").is_match(&text(keyword)) => keyword.to_string(),
        _ => String::new(),
    };
    let imdb = crate::re!(r"(?i)^tt([0-9]{5,10})$")
        .captures(&imdb_source)
        .map(|m| m[1].to_string());
    let seen_releases: Mutex<HashSet<String>> = Mutex::new(HashSet::new());
    let matched = Mutex::new(0i64);
    let (found, deferred) = (Mutex::new(0usize), Mutex::new(0usize));
    let rate_limit: Mutex<Option<CrawlError>> = Mutex::new(None);

    let listing_slots = tokio::sync::Semaphore::new(3);
    let list = |movie: Movie| {
        let (base, matched, seen_releases, found, deferred, listing_slots, rate_limit) = (
            &base,
            &matched,
            &seen_releases,
            &found,
            &deferred,
            &listing_slots,
            &rate_limit,
        );
        async move {
            let _slot = listing_slots
                .acquire()
                .await
                .map_err(|_| CrawlError::cancelled())?;
            cancellation(signal)?;
            opts.budget.check()?;
            let attempt: CrawlResult<Vec<Row>> = async {
                let html = release_listing(c, &movie, base, signal).await?;
                let releases = parse_releases(&html, &movie, base).await?;
                c.add_page();
                *matched.lock() += 1;
                let mut kept = Vec::new();
                for row in releases {
                    let key = format!(
                        "{}:{}",
                        js_string(row.get("movieId")),
                        js_string(row.get("torrentId"))
                    );
                    if !seen_releases.lock().insert(key) {
                        continue;
                    }
                    if opts.filter(&row).await {
                        kept.push(row);
                    }
                }
                Ok(kept)
            }
            .await;
            let rows = match attempt {
                Ok(rows) => rows,
                Err(error) => {
                    cancellation(signal)?;
                    record_rate_limit(rate_limit, &error);
                    opts.budget.stop(&error);
                    c.partial(&format!(
                        "Releases for {} failed: {}",
                        movie.title, error.message
                    ));
                    return Ok(Vec::new());
                }
            };
            *found.lock() += rows.len();
            if !opts.defer_details {
                return Ok(rows);
            }

            let mut batch = Vec::with_capacity(rows.len());
            for row in rows {
                match cached_detail(c, &details_url(base, &row)) {
                    Some(known) => batch.push(spread(&row, &known)),
                    None => {
                        let Ok(link) = pending_link(
                            &js_string(row.get("movieId")),
                            &js_string(row.get("torrentId")),
                        ) else {
                            continue;
                        };
                        *deferred.lock() += 1;
                        let mut pending = row;
                        pending.insert("magnet_link".into(), json!(link));
                        batch.push(pending);
                    }
                }
            }
            c.emit(batch).await?;
            Ok(Vec::new())
        }
    };
    let titles: usize;
    let listings: Vec<Vec<Row>>;
    if let Some(id) = imdb {
        let title = str_or_empty(identity.get("title")).to_string();
        let movie = Movie {
            id: id.parse().unwrap_or(0),
            title: if title.is_empty() {
                keyword.to_string()
            } else {
                title
            },
            category: if category.is_empty() {
                "Movies".into()
            } else {
                category.clone()
            },
            search_text: String::new(),
        };
        titles = 1;
        listings = vec![list(movie).await?];
    } else {
        let terms = keywords(keyword);
        if terms.is_empty() {
            return Err(CrawlError::new(
                "A title or IMDb ID is required for WatchSoMuch",
            ));
        }
        let year = opts
            .requested_year
            .clone()
            .or_else(|| {
                identity
                    .get("year")
                    .map(|v| js_string(Some(v)))
                    .filter(|y| !y.is_empty())
            })
            .or_else(|| {
                crate::re!(r"\b(?:19|20)[0-9]{2}\b")
                    .find_iter(keyword)
                    .last()
                    .map(|m| m.as_str().to_owned())
            });

        let catalogue = opts.catalog_caching().then(|| Catalogue::of(engine));
        let recent = RecentSince::new();

        let segments = map_limit(vec![0, 1, 2], 3, |segment: i32, _| {
            let (terms, category, year, catalogue, recent, rate_limit) = (
                terms.clone(),
                category.clone(),
                year.clone(),
                &catalogue,
                &recent,
                &rate_limit,
            );
            async move {
                let attempt: CrawlResult<Vec<(u8, Movie)>> = async {
                    let loaded = async {
                        cancellation(signal)?;
                        match catalogue {
                            Some(catalogue) => {
                                catalogue
                                    .segment(c.transport(), signal, segment, recent)
                                    .await
                            }
                            None => download(c.transport(), signal, segment).await,
                        }
                    }
                    .await;

                    if segment == 0 {
                        recent.set(loaded.as_ref().ok().and_then(|copy| copy.recent_since));
                    }
                    let data = loaded?.movies;
                    c.add_page();
                    blocking(move || {
                        let mut accepted = Vec::new();
                        for movie in data.iter() {
                            if let Some(score) =
                                rank_movie(movie, &terms, &category, year.as_deref())
                            {
                                accepted.push((score, movie.clone()));
                                // Bound scratch space even for extremely common words.
                                if accepted.len() > 2 * MAX_TITLES {
                                    accepted.sort_by_key(|m| std::cmp::Reverse(m.0));
                                    accepted.truncate(MAX_TITLES + 1);
                                }
                            }
                        }
                        Ok(accepted)
                    })
                    .await
                }
                .await;
                let accepted = match attempt {
                    Ok(accepted) => accepted,
                    Err(error) => {
                        cancellation(signal)?;
                        record_rate_limit(rate_limit, &error);
                        c.partial(&format!(
                            "Catalogue segment {segment} failed: {}",
                            error.message
                        ));
                        return Ok(Vec::new());
                    }
                };
                Ok(accepted)
            }
        })
        .await?;
        if c.pages_fetched() == 0 {
            let cause = rate_limit.lock().clone();
            return Err(super::indexers::wrap_source_error(
                format!("WatchSoMuch unavailable: {}", c.reason()),
                cause.as_ref(),
            ));
        }
        opts.budget.check()?;
        let mut ranked = segments.into_iter().flatten().collect::<Vec<_>>();
        ranked.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        let mut candidates = Vec::new();
        {
            let mut seen = opts.budget.titles.lock();
            for (_, movie) in ranked {
                if seen.contains(&movie.id) {
                    continue;
                }
                if seen.len() >= MAX_TITLES {
                    c.partial("Title limit reached. Some releases may be missing.");
                    break;
                }
                seen.insert(movie.id);
                candidates.push(movie);
            }
        }
        titles = candidates.len();
        listings = map_limit(candidates, 3, |movie, _| list(movie)).await?;
    }
    let candidates: Vec<Row> = listings.into_iter().flatten().collect();
    let matched = matched.into_inner();
    c.set_stat("titlesMatched", json!(matched));
    c.set_stat("releasesFound", json!(found.into_inner()));
    if opts.defer_details {
        c.set_stat("deferredDetails", json!(deferred.into_inner()));
    } else {
        map_limit(candidates, 6, |row: Row, _| {
            let (base, rate_limit) = (&base, &rate_limit);
            async move {
                let attempt: CrawlResult<()> = async {
                    let hash = resolve_detail(c, &details_url(base, &row)).await?;
                    c.emit(vec![spread(&row, &hash)]).await
                }
                .await;
                if let Err(error) = attempt {
                    cancellation(signal)?;
                    record_rate_limit(rate_limit, &error);
                    c.partial(&format!(
                        "Release {} failed: {}",
                        js_string(row.get("torrentId")),
                        error.message
                    ));
                }
                Ok(())
            }
        })
        .await?;
    }
    opts.budget.check()?;
    if (titles > 0 && matched == 0) || rate_limit.lock().is_some() {
        let cause = rate_limit.lock().clone();
        return Err(super::indexers::wrap_source_error(
            format!("WatchSoMuch unavailable: {}", c.reason()),
            cause.as_ref(),
        ));
    }
    Ok(c.rows.lock().values().cloned().collect())
}

pub async fn resolve_watchsomuch_magnet(
    engine: &Shared,
    base: &str,
    link: &str,
    log: &Log,
    opts: &AdapterOpts,
) -> CrawlResult<Row> {
    let (movie_id, torrent_id) = parse_pending(link)
        .ok_or_else(|| CrawlError::new("Invalid WatchSoMuch release reference"))?;
    let c = Context::new(engine, SOURCE, log, opts);
    let mut value = resolve_detail(
        &c,
        &format!("{base}/Movies/ajTorrentDetails.aspx?movie={movie_id}&key={torrent_id}"),
    )
    .await?;
    value.insert(
        "title".into(),
        json!(opts
            .title
            .clone()
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "WatchSoMuch release".into())),
    );
    let row = normalize_row(&value, Some(SOURCE))
        .await
        .ok_or_else(|| CrawlError::new("WatchSoMuch release has no valid magnet"))?;
    Ok(row_of(
        json!({ "info_hash": row["info_hash"], "magnet_link": row["magnet_link"] }),
    ))
}

pub async fn resolve_magnet(
    engine: &Shared,
    link: &str,
    title: &str,
) -> CrawlResult<(String, String)> {
    let opts = AdapterOpts {
        title: Some(title.to_string()),
        ..Default::default()
    };
    let log = crate::engine::search::noop_log();
    let row = resolve_watchsomuch_magnet(engine, BASE, link, &log, &opts).await?;
    Ok((
        row["info_hash"].as_str().unwrap_or("").to_string(),
        row["magnet_link"].as_str().unwrap_or("").to_string(),
    ))
}

#[cfg(test)]
mod matching_tests {
    use super::*;
    #[test]
    fn short_titles_are_complete_words_and_cjk_stays_searchable() {
        let terms = keywords("It (2017)");
        for (i, title) in [
            "It",
            "Little Mountain",
            "City Lights",
            "The Visitor",
            "The Bridge",
            "It (2017)",
            "It (1990)",
            "未来世界",
        ]
        .iter()
        .enumerate()
        {
            let m = catalog_movie(json!([i + 1, title, ""])).unwrap();
            let rank = rank_movie(&m, &terms, "Movies", Some("2017"));
            assert_eq!(rank.is_some(), matches!(i, 0 | 5 | 6), "{title}");
            if i == 5 {
                assert_eq!(rank, Some(6));
            }
            if i == 6 {
                assert_eq!(rank, Some(4));
            }
            if i == 7 {
                assert!(rank_movie(&m, &keywords("未来"), "Movies", None).is_some());
            }
        }
    }
    #[test]
    fn loading_markup_is_not_empty() {
        assert!(listing_document("<div id=TorrentsList>Loading...</div>").is_err());
        assert!(listing_document("<div id=TorrentsList>No releases</div>").is_ok());
    }
}
