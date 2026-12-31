mod request;
mod resolve;

use crate::engine::credentials;
use crate::engine::search::crawl_utils::{guess_category, parse_bugu_size};
use crate::engine::search::http::waf;
use crate::engine::search::library::write::{note_partial, save_torrents};
use crate::engine::search::sources::runtime::watch_credentials;
use crate::engine::search::task::{current_signal, with_signal, CrawlError, CrawlResult};
use crate::engine::search::util::{
    encode_uri_component, format_bytes, js_string, number, sha1_hex, str_or_empty, truthy_opt, Row,
};
use crate::engine::search::Log;
use crate::engine::Shared;
use crate::re;
use futures::future::{BoxFuture, Shared as SharedFuture};
use parking_lot::Mutex;
use request::{alist_request, AuthError};
pub use resolve::resolve_magnet;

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
    scope: String,
    host: String,
    username: String,
    password: String,
}

impl Account {
    fn current(engine: &Shared) -> Self {
        let (values, scope) = credentials::alist_snapshot(engine);
        let field = |key: &str| {
            values
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        Self {
            scope,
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
    priority: AtomicBool,
    cancel: crate::engine::search::task::Signal,
    result: SharedFuture<BoxFuture<'static, CrawlResult<Resolved>>>,
}

impl Drop for ResolutionWork {
    fn drop(&mut self) {
        self.cancel.abort(CrawlError::cancelled());
    }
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
    let active: Vec<_> = state
        .resolving
        .lock()
        .values()
        .filter_map(|(_, work)| work.upgrade())
        .collect();
    for work in active {
        work.cancel.abort(changed());
    }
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

tokio::task_local! {
    static EXPECTED_SCOPE:String;
}

pub(super) fn check_scope(actual: &str) -> CrawlResult<()> {
    if !actual.is_empty()
        && EXPECTED_SCOPE
            .try_with(|scope| scope == actual)
            .unwrap_or(false)
    {
        Ok(())
    } else {
        Err(changed())
    }
}

pub(crate) fn visible(row: &Row, scope: &str) -> bool {
    let path = str_or_empty(row.get("alist_path"));
    let link = str_or_empty(row.get("magnet_link"));
    let source = str_or_empty(row.get("source"));
    // SeedHub also uses the legacy path column to deduplicate a pending seed.
    let public_seed = path
        .strip_prefix("seedhub:")
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit()))
        && source.split(',').any(|s| s.trim() == "SeedHub");
    if (path.is_empty() || public_seed)
        && !link.to_ascii_lowercase().starts_with("pending:alist:")
        && !link.starts_with('/')
    {
        return !source
            .split(',')
            .any(|s| s.trim().eq_ignore_ascii_case("AList"));
    }
    source == "AList"
        && scoped_path(&path, scope).is_ok()
        && link == format!("pending:alist:{path}")
}

fn scoped_path<'a>(key: &'a str, scope: &str) -> CrawlResult<&'a str> {
    if scope.is_empty() {
        return Err(changed());
    }
    key.strip_prefix(scope)
        .and_then(|v| v.strip_prefix(':'))
        .filter(|v| !v.is_empty())
        .ok_or_else(changed)
}

pub async fn search(engine: &Shared, keyword: &str, log: &Log) -> CrawlResult<usize> {
    if let Some(err) = waf::cooldown_error("AList", &**log) {
        return Err(err);
    }
    log(&format!("Querying AList search API for \"{keyword}\"..."));
    let scope = credentials::alist_scope(engine);
    if scope.is_empty() {
        return Err(CrawlError::new(NOT_CONFIGURED));
    }
    match EXPECTED_SCOPE
        .scope(scope, search_inner(engine, keyword, log))
        .await
    {
        Ok(saved) => Ok(saved),
        Err(err) => {
            waf::check_waf_response("AList", &err.message, &**log);
            log(&format!("AList on-demand search failed: {}", err.message));

            Err(err)
        }
    }
}

const PAGE_SIZE: usize = 500;
#[derive(Default)]
struct Progress {
    total: Option<usize>,
    returned: usize,
    paths: HashSet<(String, String)>,
}
impl Progress {
    fn accept(&mut self, total: Option<usize>, items: &[Value]) -> CrawlResult<bool> {
        if items.len() > PAGE_SIZE {
            return Err(CrawlError::new(
                "AList page exceeded the requested row count.",
            ));
        }
        if self.total.is_some() && self.total != total {
            note_partial("AList reported inconsistent totals.");
        }
        self.total = total.or(self.total);
        let before = self.paths.len();
        let mut invalid = false;
        for item in items {
            if let (Some(parent), Some(name)) = (
                item.get("parent").and_then(Value::as_str),
                item.get("name").and_then(Value::as_str),
            ) {
                if !name.is_empty() && !name.contains('/') && parent.len() + name.len() <= 4096 {
                    self.paths.insert((parent.to_owned(), name.to_owned()));
                    continue;
                }
            }
            invalid = true;
        }
        if invalid {
            note_partial("AList returned incomplete file records.");
        }
        if !items.is_empty() && self.paths.len() == before {
            return Err(CrawlError::new(
                "AList repeated a page or returned no valid file paths.",
            ));
        }
        self.returned += items.len();
        let short = items.len() < PAGE_SIZE;
        let done = short || self.total.is_some_and(|n| self.returned >= n);
        if done && self.total.is_some_and(|n| n != self.paths.len()) {
            note_partial("The AList listing ended before its total could be verified.");
        }
        Ok(done)
    }
}

#[derive(Default)]
pub(crate) struct SearchBudget {
    pages: usize,
    bytes: usize,
    paths: HashSet<String>,
}

async fn search_variant(
    engine: &Shared,
    keyword: &str,
    kw: &str,
    log: &Log,
    started: &RequestOwner,
    budget: &Mutex<SearchBudget>,
    committed: &std::sync::atomic::AtomicUsize,
) -> CrawlResult<()> {
    let mut progress = Progress::default();
    let mut page = 1usize;
    let per_page = PAGE_SIZE;
    let shared = state(engine);
    if kw != keyword {
        log("AList: searching an alternate title.");
    }
    let url = format!("{}/api/fs/search", host(engine));
    loop {
        crate::engine::search::task::throw_if_cancelled()?;
        ensure_owner(engine, &shared, started)?;
        {
            let mut counts = budget.lock();
            if counts.pages >= 16 || counts.bytes >= 24 * 1024 * 1024 || page > 10 {
                note_partial("AList page limit reached.");
                break;
            }
            counts.pages += 1;
        }
        let response = alist_request(
            engine,
            &url,
            json!({ "parent": "/", "keywords": kw, "page": page, "per_page": per_page }),
            5_000,
        )
        .await?;
        budget.lock().bytes += response.body.len();
        let (mut body, response) =
            super::runtime::blocking(move || Ok((response.data(), response))).await?;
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
        let total = match data.get("total") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                js_string(Some(value))
                    .parse::<usize>()
                    .map_err(|_| CrawlError::new("Invalid AList total."))?,
            ),
        };
        let content = match data.get_mut("content").map(Value::take) {
            Some(Value::Array(items)) => items,
            Some(Value::Null) if total == Some(0) => Vec::new(),
            _ => return Err(CrawlError::new("Invalid AList listing content.").code("TBOT_LAYOUT")),
        };
        let done = progress.accept(total, &content)?;
        let mut rows = Vec::new();
        {
            let mut counts = budget.lock();
            for item in content
                .iter()
                .filter(|it| !truthy_opt(it.get("is_dir")) && is_torrent_name(it))
            {
                let (Some(parent), Some(name)) = (
                    item.get("parent").and_then(Value::as_str),
                    item.get("name").and_then(Value::as_str),
                ) else {
                    continue;
                };
                if parent.len() + name.len() > 4096 || name.contains('/') {
                    continue;
                }
                let key = format!("{parent}/{name}");
                if counts.paths.insert(key) {
                    rows.push(pending_row(item, &started.account.scope));
                }
            }
        }
        if !rows.is_empty() {
            ensure_owner(engine, &shared, started)?;
            let stubs: Vec<Row> = rows
                .iter()
                .filter(|row| needs_size(row))
                .take(12)
                .cloned()
                .collect();
            let saved = save_torrents(engine, rows)
                .await
                .map_err(|e| CrawlError::new(e).code("TBOT_STORAGE"))?;
            ensure_owner(engine, &shared, started)?;
            committed.fetch_add(saved, Ordering::Relaxed);
            if !stubs.is_empty() {
                spawn_size_checks(engine, stubs, log);
            }
        }
        if done {
            break;
        }
        page += 1;
    }
    Ok(())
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
    check_scope(&started.account.scope)?;
    let variants = keyword_variants(keyword);
    let ctx = crate::engine::search::library::write::current_context();
    let budget = ctx
        .map(|ctx| ctx.checkpoints.lock().alist.clone())
        .unwrap_or_default();
    let committed = std::sync::atomic::AtomicUsize::new(0);
    let batches = futures::future::join_all(
        variants
            .iter()
            .map(|kw| search_variant(engine, keyword, kw, log, &started, &budget, &committed)),
    )
    .await;
    ensure_owner(engine, &shared_state, &started)?;
    let mut failures = batches.into_iter().filter_map(Result::err);
    if let Some(err) = failures.next() {
        note_partial("Some AList pages failed. Previously verified files were kept.");
        if let Some(limit) = failures.find(crate::engine::search::scheduler::is_rate_limit_error) {
            return Err(limit);
        }
        if budget.lock().paths.is_empty()
            || err.code_is("TBOT_STORAGE")
            || crate::engine::search::scheduler::is_rate_limit_error(&err)
        {
            return Err(err);
        }
    }
    let saved = committed.load(Ordering::Relaxed);
    Ok(saved)
}

fn pending_row(item: &Value, scope: &str) -> Row {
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
    let clean_path = format!("{scope}:{clean_path}");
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
    row.insert("published_date".into(), Value::Null);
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

#[cfg(test)]
mod account_tests {
    use super::*;
    use crate::engine::fixture;
    #[test]
    fn progress_stops_on_a_repeat_and_detects_short_totals() {
        let mut pages = Progress::default();
        let batch = (0..PAGE_SIZE)
            .map(|n| json!({"name":format!("{n}.torrent"),"parent":"/dir"}))
            .collect::<Vec<_>>();
        assert!(!pages.accept(Some(1000), &batch).unwrap());
        assert!(pages.accept(Some(1000), &batch).is_err());
        assert!(pages.accept(Some(1000), &[]).unwrap());
        assert_eq!(pages.paths.len(), PAGE_SIZE);
        assert!(Progress::default()
            .accept(None, &[json!({"invalid":1})])
            .is_err());
    }
    #[tokio::test]
    async fn clear_and_relogin_hide_private_titles_and_ids() {
        let engine = fixture::engine().await;
        let mut events = credentials::subscribe(&engine);
        let values =
            json!({"host":"https://example.invalid/","username":"one","password":"fixture"});
        credentials::save(&engine, "alist", &values).await.unwrap();
        assert_eq!(events.try_recv().unwrap(), "alist");
        credentials::save(&engine, "alist", &json!({"username":"one"}))
            .await
            .unwrap();
        assert!(events.try_recv().is_err());
        assert_eq!(credentials::value(&engine, "alist", "password"), "fixture");
        let scope = credentials::alist_scope(&engine);
        let test = json!({"name":"Example Movie 2025 1080p.torrent","parent":"/Root","size":5020400000i64});
        let private = pending_row(&test, &scope);
        assert_eq!(
            save_torrents(&engine, vec![private.clone()]).await.unwrap(),
            1
        );
        let path = "/api/torrents?source=AList&query=Example%20Movie&enrich=0";
        let (status, result) = fixture::call(&engine, path, None).await;
        assert_eq!(status, 200);
        let rows = result["items"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{result}");
        let resolve = format!("/api/torrents/{}/resolve-magnet", rows[0]["id"]);
        let old = json!({"name":"Example Movie 2025 720p.torrent","parent":"/Root"});
        let mut unowned = pending_row(&old, "legacy");
        unowned.insert("alist_path".into(), json!("/Root/old.torrent"));
        save_torrents(&engine, vec![unowned]).await.unwrap();
        engine.db.run("INSERT INTO torrents(title,clean_title,source,alist_path,magnet_link,info_hash,category) VALUES('Example Movie 2025 2160p','Example Movie','SeedHub','seedhub:137','magnet:?xt=urn:btih:1111111111111111111111111111111111111111','1111111111111111111111111111111111111111','Movies')",vec![]).await.unwrap();
        for incoming in [
            json!({"username":"two","password":"second"}),
            json!({}),
            values,
        ] {
            credentials::save(&engine, "alist", &incoming)
                .await
                .unwrap();
            assert_eq!(events.try_recv().unwrap(), "alist");
            assert!(events.try_recv().is_err());
            let now = credentials::alist_scope(&engine);
            assert_ne!(scope, now);
            assert_ne!(private["info_hash"], pending_row(&test, &now)["info_hash"]);
            assert_eq!(
                fixture::call(&engine, path, None).await.1["items"],
                json!([])
            );
            assert_eq!(
                fixture::call(&engine, &resolve, Some(json!({}))).await.0,
                404
            );
            let public = fixture::call(&engine, &path.replace("AList", "All"), None)
                .await
                .1;
            assert_eq!(public["items"].as_array().unwrap().len(), 1);
            assert_eq!(public["items"][0]["source"], "SeedHub");
        }
        fixture::close(engine).await;
    }
}
