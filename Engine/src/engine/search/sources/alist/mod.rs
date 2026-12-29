mod request;
mod resolve;

use crate::engine::credentials;
use crate::engine::search::crawl_utils::{guess_category, parse_bugu_size};
use crate::engine::search::http::waf;
use crate::engine::search::library::write::save_torrents;
use crate::engine::search::sources::runtime::watch_credentials;
use crate::engine::search::task::{current_signal, with_signal, CrawlError, CrawlResult};
use crate::engine::search::util::{
    encode_uri_component, format_bytes, iso_now, js_string, number, parse_int, sha1_hex,
    str_or_empty, truthy, truthy_opt, Row,
};
use crate::engine::search::Log;
use crate::engine::Shared;
use crate::re;
use futures::future::{BoxFuture, Shared as SharedFuture};
use parking_lot::Mutex;
use request::{alist_request, AuthError};
pub use resolve::{get_raw_url, resolve_magnet, MISSING_FILE_CODE};

use resolve::resolve_pending_sizes_in_background;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};

#[derive(Clone)]
pub struct Resolved {
    pub magnet_link: String,
    pub info_hash: String,
    pub size_bytes: i64,
}

const CHANGED: &str = "AList login details changed. Search again to use the updated account.";
const NOT_CONFIGURED: &str =
    "AList is not configured. Check the server address, username and password in Settings.";

fn status_code(value: &Value) -> Option<u16> {
    let code = value.get("code")?;
    if let Some(n) = code.as_u64() {
        u16::try_from(n).ok()
    } else {
        code.as_str()?.trim().parse().ok()
    }
}

#[test]
fn accepts_numeric_and_string_status_codes() {
    assert_eq!(status_code(&json!({"code":"200"})), Some(200));
    assert_eq!(status_code(&json!({"code":403})), Some(403));
    assert_eq!(status_code(&json!({"code":"401"})), Some(401));
    assert_eq!(status_code(&json!({"code":false})), None);
    assert_eq!(status_code(&json!({})), None);
}
const SEED_ROOT: &str = "/种子库";

#[derive(Clone, PartialEq, Eq)]
struct Account {
    host: String,
    username: String,
    password: String,
}

impl Account {
    fn current(engine: &Shared) -> Self {
        let values = credentials::snapshot(engine, "alist");
        let field = |key: &str| {
            values
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        Self {
            host: field("host"),
            username: field("username"),
            password: field("password"),
        }
    }

    fn configured(&self) -> bool {
        !self.host.is_empty() && !self.username.is_empty() && !self.password.is_empty()
    }
}

#[derive(Clone)]
struct RequestOwner {
    account: Account,
    revision: u64,
}

type PathKey = (u64, String);

#[derive(Default)]
struct State {
    account: Mutex<Option<Account>>,
    token: Mutex<Option<(u64, String)>>,
    login_lock: tokio::sync::Mutex<()>,
    logins: Mutex<(u64, u64)>,
    last_auth_error: Mutex<Option<AuthError>>,
    local_revision: AtomicU64,
    download_lock: tokio::sync::Mutex<()>,
    subscribed: AtomicBool,
    resolved: Mutex<indexmap::IndexMap<PathKey, (std::time::Instant, String, i64)>>,
    resolving: Mutex<HashMap<PathKey, (u64, Weak<ResolutionWork>)>>,
    next_resolution: AtomicU64,
    failed_sizes: Mutex<indexmap::IndexMap<PathKey, std::time::Instant>>,
}

struct ResolutionWork {
    result: SharedFuture<BoxFuture<'static, CrawlResult<Resolved>>>,
}

struct ResolutionGuard {
    state: Arc<State>,
    key: (u64, String),
    id: u64,
}

impl Drop for ResolutionGuard {
    fn drop(&mut self) {
        let mut pending = self.state.resolving.lock();
        if pending.get(&self.key).is_some_and(|(id, _)| *id == self.id) {
            pending.remove(&self.key);
        }
    }
}

const RESOLVED_TTL: std::time::Duration = std::time::Duration::from_secs(30 * 60);
const RESOLVED_LIMIT: usize = 256;

fn cached_resolution(state: &State, file_path: &str, title: &str) -> Option<Resolved> {
    let key = (revision(state), file_path.to_string());
    let cache = state.resolved.lock();
    let (at, info_hash, size) = cache.get(&key)?;
    (at.elapsed() < RESOLVED_TTL).then(|| Resolved {
        magnet_link: magnet_for(info_hash, title),
        info_hash: info_hash.clone(),
        size_bytes: *size,
    })
}

fn remember_resolution(
    state: &State,
    revision_at_start: u64,
    file_path: &str,
    resolved: &Resolved,
) {
    if revision(state) != revision_at_start {
        return;
    }
    let mut cache = state.resolved.lock();
    cache.shift_remove(&(revision_at_start, file_path.to_string()));
    cache.insert(
        (revision_at_start, file_path.to_string()),
        (
            std::time::Instant::now(),
            resolved.info_hash.clone(),
            resolved.size_bytes,
        ),
    );
    while cache.len() > RESOLVED_LIMIT {
        cache.shift_remove_index(0);
    }
    state
        .failed_sizes
        .lock()
        .shift_remove(&(revision_at_start, file_path.to_string()));
}

const FAILED_SIZE_TTL: std::time::Duration = std::time::Duration::from_secs(10 * 60);
const FAILED_SIZE_LIMIT: usize = 4096;

fn recently_failed(state: &State, file_path: &str) -> bool {
    state
        .failed_sizes
        .lock()
        .get(&(revision(state), file_path.to_string()))
        .is_some_and(|at| at.elapsed() < FAILED_SIZE_TTL)
}

fn remember_failed_size(state: &State, revision_at_start: u64, file_path: &str) {
    if revision(state) != revision_at_start {
        return;
    }
    let mut failed = state.failed_sizes.lock();
    failed.shift_remove(&(revision_at_start, file_path.to_string()));
    failed.insert(
        (revision_at_start, file_path.to_string()),
        std::time::Instant::now(),
    );
    while failed.len() > FAILED_SIZE_LIMIT {
        failed.shift_remove_index(0);
    }
}

fn magnet_for(info_hash: &str, title: &str) -> String {
    format!(
        "magnet:?xt=urn:btih:{info_hash}&dn={}&tr=udp://tracker.opentrackr.org:1337/announce&tr=udp://tracker.coppersurfer.tk:6969/announce&tr=udp://tracker.openbittorrent.com:80/announce&tr=open.demonii.com:1337/announce",
        encode_uri_component(title)
    )
}

fn state(engine: &Shared) -> Arc<State> {
    let state = engine.ext(State::default);
    capture_owner(engine, &state);
    if !state.subscribed.swap(true, Ordering::SeqCst) {
        watch_credentials(engine, "alist", refresh_engine);
    }
    state
}

fn revision(state: &State) -> u64 {
    state.local_revision.load(Ordering::SeqCst)
}

fn invalidate_account(state: &State) {
    state.local_revision.fetch_add(1, Ordering::SeqCst);
    *state.token.lock() = None;
    *state.last_auth_error.lock() = None;
}

fn capture_owner(engine: &Shared, state: &State) -> RequestOwner {
    let mut known = state.account.lock();
    let account = Account::current(engine);
    if known.as_ref().is_some_and(|previous| previous != &account) {
        invalidate_account(state);
    }
    *known = Some(account.clone());
    RequestOwner {
        account,
        revision: revision(state),
    }
}

fn refresh_engine(engine: &Shared) {
    capture_owner(engine, &engine.ext(State::default));
}

fn ensure_owner(engine: &Shared, state: &State, started: &RequestOwner) -> CrawlResult<()> {
    let current = capture_owner(engine, state);
    if current.revision == started.revision && current.account == started.account {
        Ok(())
    } else {
        Err(changed())
    }
}

fn host(engine: &Shared) -> String {
    credentials::value(engine, "alist", "host")
}

fn changed() -> CrawlError {
    CrawlError::new(CHANGED).code("ALIST_CREDENTIALS_CHANGED")
}

fn ensure_revision(state: &State, started: u64) -> CrawlResult<()> {
    if revision(state) == started {
        Ok(())
    } else {
        Err(changed())
    }
}

fn js_concat(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        v => js_string(v),
    }
}

fn is_torrent_name(item: &Value) -> bool {
    item.get("name")
        .and_then(Value::as_str)
        .is_some_and(|n| re!(r"(?i)\.torrent$").is_match(n))
}

pub async fn search(engine: &Shared, keyword: &str, log: &Log) -> CrawlResult<usize> {
    if let Some(err) = waf::cooldown_error("AList", &**log) {
        return Err(err);
    }
    log(&format!("Querying AList search API for \"{keyword}\"..."));
    match search_inner(engine, keyword, log).await {
        Ok(saved) => Ok(saved),
        Err(err) => {
            waf::check_waf_response("AList", &err.message, &**log);
            log(&format!("AList on-demand search failed: {}", err.message));

            Err(err)
        }
    }
}

async fn search_variant(
    engine: &Shared,
    keyword: &str,
    kw: &str,
    log: &Log,
) -> CrawlResult<Vec<Value>> {
    if kw != keyword {
        log(&format!(
            "AList search: Also trying keyword variant \"{kw}\"..."
        ));
    }
    let mut items = Vec::new();
    let mut page: i64 = 1;

    let per_page: i64 = 500;
    let mut total_files: i64 = 0;
    let url = format!("{}/api/fs/search", host(engine));
    loop {
        let response = alist_request(
            engine,
            &url,
            json!({ "parent": "/", "keywords": kw, "page": page, "per_page": per_page }),
            5_000,
        )
        .await?;
        let mut body = response.data();
        if !body.is_object() {
            let raw = response.text();
            let blocked = waf::check_waf_response("AList", &raw, &**log)
                || super::runtime::is_challenge(&raw);
            let mut err = if blocked {
                CrawlError::new("AList returned a WAF/challenge page instead of search JSON.")
                    .code("TBOT_SOURCE_BLOCKED")
            } else {
                CrawlError::new("AList returned a non-JSON search response.")
                    .code("TBOT_INVALID_SOURCE_BODY")
            };
            err.status = Some(response.status);
            err.has_response = true;
            err.retry_after = response.header("retry-after");
            return Err(err);
        }
        match status_code(&body) {
            Some(200) => {}
            Some(code) => {
                let message = body["message"].as_str().unwrap_or("").to_lowercase();
                if message.contains("search not available")
                    || message.contains("search is disabled")
                    || message.contains("search not enabled")
                    || message.contains("search index")
                {
                    return Err(CrawlError::new("AList search index unavailable."));
                }
                return Err(CrawlError::new(format!(
                    "AList search failed (code {code})"
                )));
            }
            None => {
                let mut err = CrawlError::new(
                    "AList returned an invalid search response (missing status code).",
                )
                .code("TBOT_INVALID_SOURCE_BODY");
                err.status = Some(response.status);
                err.has_response = true;
                err.data = Some(Box::new(body));
                return Err(err);
            }
        }
        let Some(data) = body.get_mut("data").filter(|d| d.is_object()) else {
            let mut err =
                CrawlError::new("AList returned an invalid search response (missing data).")
                    .code("TBOT_INVALID_SOURCE_BODY");
            err.status = Some(response.status);
            err.has_response = true;
            err.data = Some(Box::new(body));
            return Err(err);
        };
        let total = data
            .get("total")
            .filter(|t| truthy(t))
            .map(|t| js_string(Some(t)));

        let content = match data.get_mut("content") {
            Some(Value::Null) => break,
            Some(content) => content.take(),
            None => {
                let mut err =
                    CrawlError::new("AList returned an invalid search response (missing content).")
                        .code("TBOT_INVALID_SOURCE_BODY");
                err.status = Some(response.status);
                err.has_response = true;
                return Err(err);
            }
        };
        let Value::Array(content) = content else {
            return Err(CrawlError::new(
                "response.data.data.content is not iterable",
            ));
        };
        if content.is_empty() {
            break;
        }

        if page == 1 {
            if let Some(total) = total {
                total_files = parse_int(&total).unwrap_or(0);
                log(&format!(
                    "AList search: Total matching files for \"{kw}\": {total_files}"
                ));
            }
        }

        let returned = content.len() as i64;
        items.extend(
            content
                .into_iter()
                .filter(|it| !truthy_opt(it.get("is_dir")) && is_torrent_name(it)),
        );

        if total_files > 0 && page * per_page >= total_files {
            break;
        }
        if returned < per_page {
            break;
        }
        page += 1;
    }
    Ok(items)
}

fn keyword_variants(keyword: &str) -> Vec<String> {
    let colon_free = keyword.replace(':', " ");
    let dotted = re!(r"\s")
        .is_match(&colon_free)
        .then(|| re!(r"\s+").replace_all(&colon_free, ".").into_owned());
    let mut variants: Vec<String> = Vec::new();
    for kw in [Some(colon_free.as_str()), dotted.as_deref(), Some(keyword)]
        .into_iter()
        .flatten()
    {
        let cleaned = re!(r"\s+").replace_all(kw, " ").trim().to_string();
        if cleaned.encode_utf16().count() >= 2 && !variants.contains(&cleaned) {
            variants.push(cleaned);
        }
    }
    variants
}

async fn search_inner(engine: &Shared, keyword: &str, log: &Log) -> CrawlResult<usize> {
    let shared_state = state(engine);
    let started = capture_owner(engine, &shared_state);
    let variants = keyword_variants(keyword);
    let batches = futures::future::join_all(
        variants
            .iter()
            .map(|kw| search_variant(engine, keyword, kw, log)),
    )
    .await;

    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut all_items: Vec<Value> = Vec::new();
    let mut errors: Vec<CrawlError> = Vec::new();
    for batch in batches {
        match batch {
            Err(err) => {
                if err.code_is("ALIST_CREDENTIALS_CHANGED") {
                    return Err(err);
                }
                errors.push(err);
            }
            Ok(items) => {
                for it in items {
                    let key = format!(
                        "{}/{}",
                        js_concat(it.get("parent")),
                        js_concat(it.get("name"))
                    );
                    if seen_paths.insert(key) {
                        all_items.push(it);
                    }
                }
            }
        }
    }
    ensure_owner(engine, &shared_state, &started)?;
    if all_items.is_empty() {
        if let Some(first) = errors.first() {
            return Err(first.clone());
        }
    }
    for err in &errors {
        log(&format!(
            "AList search: keyword variant failed: {}",
            err.message
        ));
    }

    if all_items.is_empty() {
        log("AList search: No matching torrent files found.");
        return Ok(0);
    }

    log(&format!(
        "AList search: Found {} torrents total. Saving with pending status...",
        all_items.len()
    ));

    let rows: Vec<Row> = all_items.iter().map(pending_row).collect();

    let stubs: Vec<Row> = rows.iter().filter(|row| needs_size(row)).cloned().collect();
    ensure_owner(engine, &shared_state, &started)?;
    let saved = save_torrents(engine, rows).await.map_err(CrawlError::new)?;
    log(&format!(
        "AList search: Saved {saved} torrents to database."
    ));
    if ensure_owner(engine, &shared_state, &started).is_ok() {
        spawn_size_checks(engine, stubs, log);
    }
    Ok(saved)
}

fn pending_row(item: &Value) -> Row {
    let name = str_or_empty(item.get("name"));
    let title = re!(r"(?i)\.torrent$").replace(&name, "").into_owned();
    let parent = str_or_empty(item.get("parent"));
    let clean_parent = parent
        .strip_prefix(SEED_ROOT)
        .unwrap_or(&parent)
        .to_string();
    let clean_path = format!(
        "{}{name}",
        if clean_parent.ends_with('/') {
            clean_parent
        } else {
            format!("{clean_parent}/")
        }
    );
    let category = if clean_path.to_lowercase().contains("高清剧集网")
        || guess_category(&title) == "TV Shows"
    {
        "TV Shows"
    } else {
        "Movies"
    };
    let pending_magnet = format!("pending:alist:{clean_path}");
    let hash = sha1_hex(&pending_magnet);

    let item_size = {
        let n = number(item.get("size"));
        if n.is_finite() && n != 0.0 {
            n
        } else {
            0.0
        }
    };
    let (parsed_bytes, parsed_text) = parse_bugu_size(&title);
    let size_bytes = if parsed_bytes != 0 {
        json!(parsed_bytes)
    } else {
        crate::engine::search::util::json_num(item_size)
    };
    let size_text = if parsed_bytes != 0 {
        parsed_text
    } else {
        format_bytes(item_size)
    };

    let mut row = Row::new();
    row.insert("title".into(), json!(title));
    row.insert("info_hash".into(), json!(hash));
    row.insert("magnet_link".into(), json!(pending_magnet));
    row.insert("alist_path".into(), json!(clean_path));
    row.insert("size_bytes".into(), size_bytes);
    row.insert("size_text".into(), json!(size_text));
    row.insert("seeders".into(), json!(100));
    row.insert("leechers".into(), json!(0));
    row.insert("category".into(), json!(category));
    row.insert("source".into(), json!("AList"));
    row.insert("published_date".into(), json!(iso_now()));
    row
}

fn spawn_size_checks(engine: &Shared, stubs: Vec<Row>, log: &Log) {
    let engine = engine.clone();
    let log = log.clone();
    let signal = current_signal();
    tokio::spawn(async move {
        let work = resolve_pending_sizes_in_background(engine, stubs, log.clone());
        let result = match &signal {
            Some(signal) => with_signal(signal.clone(), work).await,
            None => work.await,
        };
        if let Err(err) = result {
            if !signal.as_ref().is_some_and(|signal| signal.aborted()) {
                log(&format!(
                    "AList background size resolution failed: {}",
                    err.message
                ));
            }
        }
    });
}

fn needs_size(row: &Row) -> bool {
    let size = number(row.get("size_bytes"));
    size.is_nan() || size <= 1024.0 * 1024.0
}
