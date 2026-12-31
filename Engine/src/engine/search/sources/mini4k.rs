use crate::engine::browser::mini4k::SIGN_IN_BLOCKED;
use crate::engine::credentials;
use crate::engine::search::crawl_utils::{
    extract_magnet_hashes_from_html, is_mini4k_login_html, limit_concurrency_with_pacing,
    magnet_from_hash, parse_bugu_size, torrent_metadata,
};
use crate::engine::search::http::{send, waf, Req, Resp};
use crate::engine::search::library::{
    mini4k as subjects,
    write::{note_partial, save_torrents},
};
use crate::engine::search::sources::indexers::text_of;
use crate::engine::search::task::{
    current_signal, throw_if_cancelled, with_signal, CrawlError, CrawlResult,
};
use crate::engine::search::util::{encode_uri_component, js_string, Row};
use crate::engine::search::{noop_log, Log};
use crate::engine::Shared;
use crate::re;
use futures::future::{BoxFuture, FutureExt, Shared as SharedFuture};
use parking_lot::Mutex;
use scraper::{ElementRef, Html, Selector};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

const BASE: &str = "https://mini4k.io";
const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Safari/537.36";
const CHANGED: &str = "Mini4K login details changed. Search again to use the updated account.";

pub struct Session {
    pub cookie_header: String,
    pub user_agent: String,
}

type LoginFuture = SharedFuture<BoxFuture<'static, Result<Arc<Session>, CrawlError>>>;

#[derive(Default)]
struct Inner {
    login: Option<LoginFuture>,
    session: Option<Arc<Session>>,
    user_agent: Option<String>,

    needs_cookie_login: bool,

    replaced_session: Option<Arc<Session>>,

    renewal_missed: Option<std::time::Instant>,

    verification_required: bool,
}

impl Inner {
    fn recent_login_failure(&self) -> bool {
        let delay = if self.verification_required {
            RENEWAL_RETRY_AFTER
        } else {
            std::time::Duration::from_secs(45)
        };
        self.renewal_missed.is_some_and(|at| at.elapsed() < delay)
    }

    fn resolution_paused(&self) -> bool {
        self.verification_required && self.recent_login_failure()
    }

    fn login_failed(&mut self, using_browser: bool, message: &str) {
        self.verification_required = using_browser && message == SIGN_IN_BLOCKED;
        self.login = None;
        if using_browser {
            self.session = self.replaced_session.take();
            self.renewal_missed = Some(std::time::Instant::now());
        } else {
            self.replaced_session = None;
        }
    }
}

struct State {
    inner: Mutex<Inner>,
    local_revision: AtomicU64,
    renewing: tokio::sync::watch::Sender<bool>,
}

pub fn origin(engine: &Shared) -> String {
    base(engine)
}

fn base(engine: &Shared) -> String {
    let _ = engine;
    BASE.to_string()
}

fn state(engine: &Shared) -> Arc<State> {
    engine.ext(|| State {
        inner: Mutex::default(),
        local_revision: AtomicU64::new(0),
        renewing: tokio::sync::watch::channel(false).0,
    })
}

pub fn mark_renewing(engine: &Shared, active: bool) {
    state(engine).renewing.send_replace(active);
}

pub fn clear_session(engine: &Shared) -> Result<(), String> {
    let state = state(engine);
    let mut inner = state.inner.lock();
    state.local_revision.fetch_add(1, Ordering::SeqCst);
    *inner = Inner {
        needs_cookie_login: true,
        ..Inner::default()
    };
    state.renewing.send_replace(false);
    crate::engine::browser::mini4k::clear_login_files(engine)
}

fn revision(state: &State) -> u64 {
    state.local_revision.load(Ordering::SeqCst)
}

pub fn apply_verified_session(
    engine: &Shared,
    cookies: String,
    user_agent: Option<String>,
) -> Result<(), String> {
    if cookies.trim().is_empty()
        || cookies.contains(['\r', '\n'])
        || user_agent
            .as_ref()
            .is_some_and(|s| s.contains(['\r', '\n']))
    {
        return Err("Invalid Mini4K browser session.".into());
    }
    let persist_ua = user_agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let st = state(engine);
    let mut inner = st.inner.lock();
    crate::engine::browser::mini4k::save_login_files(engine, Some(&cookies), persist_ua)?;
    crate::engine::browser::mini4k::clear_rejected_login();
    st.local_revision.fetch_add(1, Ordering::SeqCst);
    if let Some(ua) = persist_ua {
        inner.user_agent = Some(ua.to_string());
    }
    let ua = user_agent_from_inner(engine, &mut inner);
    inner.session = Some(Arc::new(Session {
        cookie_header: cookies,
        user_agent: ua,
    }));
    inner.login = None;
    inner.replaced_session = None;
    inner.renewal_missed = None;
    inner.verification_required = false;
    inner.needs_cookie_login = false;
    st.renewing.send_replace(false);
    Ok(())
}

fn cookie_file(engine: &Shared) -> PathBuf {
    crate::engine::browser::mini4k::cookie_file(engine)
}

fn ua_file(engine: &Shared) -> PathBuf {
    crate::engine::browser::mini4k::ua_file(engine)
}

fn user_agent_from_inner(engine: &Shared, inner: &mut Inner) -> String {
    if let Some(ua) = inner.user_agent.clone() {
        return ua;
    }
    if let Ok(saved) = std::fs::read_to_string(ua_file(engine)) {
        let saved = saved.trim();
        if !saved.is_empty() {
            inner.user_agent = Some(saved.to_string());
            return saved.to_string();
        }
    }
    DEFAULT_UA.to_string()
}

fn user_agent(engine: &Shared, state: &State) -> String {
    user_agent_from_inner(engine, &mut state.inner.lock())
}

pub fn normalize_cookie_header(value: &str) -> String {
    let text = value.trim();
    if text.is_empty() {
        return String::new();
    }
    let pair = |name: &str, v: &Value| format!("{name}={}", js_string(Some(v)));
    if let Ok(parsed) = serde_json::from_str::<Value>(text) {
        match parsed {
            Value::Array(cookies) => {
                return cookies
                    .iter()
                    .filter_map(|c| {
                        let name = c
                            .get("name")
                            .filter(|n| crate::engine::search::util::truthy(n))?;
                        let v = c.get("value")?;
                        Some(pair(&js_string(Some(name)), v))
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
            }
            Value::Object(map) => {
                return map
                    .iter()
                    .filter(|(name, _)| !name.is_empty())
                    .map(|(name, v)| pair(name, v))
                    .collect::<Vec<_>>()
                    .join("; ");
            }
            _ => {}
        }
    }
    re!(r";\s*")
        .split(text)
        .map(str::trim)
        .filter(|part| {
            let name = part.split('=').next().unwrap_or("");
            !part.is_empty()
                && part.contains('=')
                && !re!(r"(?i)^(path|domain|expires|max-age|secure|httponly|samesite)$")
                    .is_match(name)
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn manual_cookie_header(engine: &Shared) -> Result<Option<(String, String)>, String> {
    let env = |key: &str| engine.config.raw(key).filter(|v| !v.is_empty());
    let env_cookie = normalize_cookie_header(
        &env("MINI4K_COOKIE")
            .or_else(|| env("MINI4K_COOKIE_HEADER"))
            .unwrap_or_default(),
    );
    if !env_cookie.is_empty() {
        return Ok(Some((env_cookie, "MINI4K_COOKIE".into())));
    }
    let file = cookie_file(engine);
    if file.exists() {
        let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
        let file_cookie = normalize_cookie_header(&text);
        if !file_cookie.is_empty() {
            let source = file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            return Ok(Some((file_cookie, source)));
        }
    }
    Ok(None)
}

async fn browser_login(
    engine: &Shared,
    log: &Log,
    force: bool,
) -> CrawlResult<crate::engine::browser::mini4k::BrowserLogin> {
    let line = |m: &str| log(m);
    crate::engine::browser::mini4k::login_mini4k(engine, force, true, &line)
        .await
        .map_err(CrawlError::new)
}

async fn login_mini4k(
    engine: &Shared,
    state: &State,
    log: &Log,
    force_browser_login: bool,
) -> CrawlResult<crate::engine::browser::mini4k::BrowserLogin> {
    use crate::engine::browser::mini4k::BrowserLogin;
    let username = credentials::value(engine, "mini4k", "username")
        .trim()
        .to_string();
    let password = credentials::value(engine, "mini4k", "password");
    let needs_cookie_login = state.inner.lock().needs_cookie_login;

    if !force_browser_login && !needs_cookie_login {
        match manual_cookie_header(engine) {
            Ok(Some((cookie_header, source))) => {
                log(&format!(
                    "Mini4k: Got cookies from {}",
                    if source.is_empty() {
                        "cookie file"
                    } else {
                        &source
                    }
                ));
                return Ok(BrowserLogin {
                    cookies: cookie_header,
                    user_agent: None,
                    persist_cookies: false,
                });
            }
            Ok(None) => {}
            Err(e) => log(&format!("Mini4k: Cookie file lookup error: {e}")),
        }
        log("Mini4k: No stored cookies; using public HTTP (browser login only if Mini4k blocks the request).");
        return Ok(BrowserLogin {
            cookies: String::new(),
            user_agent: None,
            persist_cookies: false,
        });
    }

    if !force_browser_login {
        log("Mini4k: Mini4k is challenging cookieless requests; going straight to browser login.");
    } else {
        log("Mini4k: Forcing fresh browser login (stored cookies produced an anonymous session).");
    }

    if username.is_empty() || password.is_empty() {
        log("Mini4k: No account credentials configured; collecting Cloudflare cookies only.");
    }

    browser_login(engine, log, force_browser_login).await
}

async fn get_session(
    engine: &Shared,
    log: &Log,
    force_browser_login: bool,
) -> CrawlResult<Arc<Session>> {
    let state = state(engine);
    let login = {
        let mut inner = state.inner.lock();

        if let Some(login) = inner.login.clone() {
            login
        } else if let (Some(session), false) = (inner.session.clone(), force_browser_login) {
            return Ok(session);
        } else if inner.recent_login_failure() && (force_browser_login || inner.needs_cookie_login)
        {
            return Err(CrawlError::new(
                "Mini4K sign-in is temporarily paused after a failed attempt.",
            ));
        } else {
            start_login(
                engine,
                &state,
                &mut inner,
                log,
                force_browser_login,
                current_signal(),
            )
        }
    };
    login.await
}

fn start_login(
    engine: &Shared,
    state: &Arc<State>,
    inner: &mut Inner,
    log: &Log,
    force_browser_login: bool,
    signal: Option<crate::engine::search::task::Signal>,
) -> LoginFuture {
    let using_browser = force_browser_login || inner.needs_cookie_login;
    let rev = revision(state);
    let (task_engine, task_state, task_log) = (engine.clone(), state.clone(), log.clone());

    let work = async move {
        let login = login_mini4k(&task_engine, &task_state, &task_log, force_browser_login);
        let deadline = std::time::Duration::from_secs(30);
        let result = tokio::time::timeout(deadline, login)
            .await
            .unwrap_or_else(|_| {
                Err(CrawlError::new(
                    "Mini4K sign-in timed out. Try again later.",
                ))
            });
        match result {
            Ok(login) => {
                let mut inner = task_state.inner.lock();
                if rev != revision(&task_state) {
                    return Err(CrawlError::new(CHANGED));
                }
                let persist_ua = login
                    .user_agent
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(real_ua) = persist_ua {
                    inner.user_agent = Some(real_ua.to_string());
                }
                let cookies_to_save = login.persist_cookies.then_some(login.cookies.as_str());
                if cookies_to_save.is_some() || persist_ua.is_some() {
                    if let Err(message) = crate::engine::browser::mini4k::save_login_files(
                        &task_engine,
                        cookies_to_save,
                        persist_ua,
                    ) {
                        inner.login_failed(using_browser, &message);
                        return Err(CrawlError::new(message));
                    }
                }
                let ua = user_agent_from_inner(&task_engine, &mut inner);
                let session = Arc::new(Session {
                    cookie_header: login.cookies,
                    user_agent: ua,
                });
                inner.session = Some(session.clone());
                inner.login = None;
                inner.replaced_session = None;
                if using_browser {
                    inner.renewal_missed = None;
                    inner.verification_required = false;
                }
                Ok(session)
            }
            Err(err) => {
                let mut inner = task_state.inner.lock();
                if rev == revision(&task_state) {
                    inner.login_failed(using_browser, &err.message);
                }
                Err(err)
            }
        }
    };
    let handle = tokio::spawn(async move {
        match signal {
            Some(signal) => with_signal(signal, work).await,
            None => work.await,
        }
    });
    let wrapper_state = state.clone();
    let shared = async move {
        let joined = handle.await;

        if joined.is_err() {
            let mut inner = wrapper_state.inner.lock();
            if rev == revision(&wrapper_state) {
                inner.login = None;
                inner.replaced_session = None;
            }
        }
        joined.map_err(|e| CrawlError::new(e.to_string()))?
    }
    .boxed()
    .shared();
    inner.login = Some(shared.clone());
    shared
}

struct Recovered {
    session: Arc<Session>,
    retry_count: u32,
    session_retry_count: u32,
}

async fn recover_session(
    engine: &Shared,
    failed: Option<&Arc<Session>>,
    log: &Log,
    retry_count: u32,
    session_retry_count: u32,
) -> CrawlResult<Option<Recovered>> {
    throw_if_cancelled()?;
    let state = state(engine);
    enum Action {
        GiveUp,
        WaitRenewed(LoginFuture),
        UseRenewed(Arc<Session>),
        StartRefresh(LoginFuture),
    }

    let action = {
        let mut inner = state.inner.lock();
        if let Some(login) = inner.login.clone() {
            Action::WaitRenewed(login)
        } else if let Some(cached) = inner
            .session
            .as_ref()
            .filter(|cached| !failed.is_some_and(|f| Arc::ptr_eq(cached, f)))
            .cloned()
        {
            if session_retry_count == 0 {
                Action::GiveUp
            } else {
                Action::UseRenewed(cached)
            }
        } else if retry_count == 0 || inner.recent_login_failure() {
            Action::GiveUp
        } else {
            inner.replaced_session = inner.session.take().or_else(|| failed.cloned());
            Action::StartRefresh(start_login(
                engine,
                &state,
                &mut inner,
                log,
                true,
                current_signal(),
            ))
        }
    };
    match action {
        Action::GiveUp => Ok(None),
        Action::WaitRenewed(login) => {
            log("Mini4k: Retrying with the renewed session.");
            let session = login.await?;
            Ok(Some(Recovered {
                session,
                retry_count,
                session_retry_count: session_retry_count.saturating_sub(1),
            }))
        }
        Action::UseRenewed(session) => {
            log("Mini4k: Retrying with the renewed session.");
            Ok(Some(Recovered {
                session,
                retry_count,
                session_retry_count: session_retry_count.saturating_sub(1),
            }))
        }
        Action::StartRefresh(login) => {
            log("Mini4k: Current session expired. Refreshing login...");
            let session = login.await?;
            Ok(Some(Recovered {
                session,
                retry_count: retry_count - 1,
                session_retry_count,
            }))
        }
    }
}

pub fn response_is_login_page(final_url: &str, requested_url: &str) -> bool {
    let path = url::Url::parse(final_url)
        .map(|u| {
            format!(
                "{}{}",
                u.path(),
                u.query().map(|q| format!("?{q}")).unwrap_or_default()
            )
        })
        .unwrap_or_default();
    if re!(r"(?i)/user/login").is_match(&path) {
        return true;
    }
    let final_url = if final_url.is_empty() {
        requested_url
    } else {
        final_url
    };
    re!(r"(?i)/user/login").is_match(final_url)
}

pub fn looks_like_cloudflare_challenge(html: &str) -> bool {
    if html.is_empty() {
        return false;
    }

    re!(r"(?i)<title[^>]*>\s*(?:Just a moment|Attention required|请稍候|請稍候)").is_match(html)
        || re!(r"(?i)cf-browser-verification|cf-challenge-running|_cf_chl_opt\s*=").is_match(html)
}

pub fn url_host_allowed_for_cookie(url: &str) -> bool {
    url::Url::parse(url)
        .ok()
        .filter(|u| u.scheme() == "https")
        .and_then(|u| u.host_str().map(str::to_string))
        .is_some_and(|host| re!(r"(?i)(^|\.)mini4k\.(io|com)$").is_match(&host))
}

struct Fetch<'a> {
    url: &'a str,
    log: &'a Log,
    headers: Vec<(String, String)>,
    timeout: u64,
    retry_count: u32,
    binary: bool,

    search: bool,
}

impl<'a> Fetch<'a> {
    fn new(url: &'a str, log: &'a Log) -> Self {
        Fetch {
            url,
            log,
            headers: Vec::new(),
            timeout: 15_000,
            retry_count: 1,
            binary: false,
            search: false,
        }
    }
}

pub fn login_running(engine: &Shared) -> bool {
    state(engine).inner.lock().login.is_some()
}

async fn search_session(engine: &Shared, log: &Log) -> CrawlResult<Arc<Session>> {
    // A WebKit renewal belongs to Mini4K, never to the entire source group.
    let mut pending = state(engine).renewing.subscribe();
    if *pending.borrow() {
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(13),
            pending.wait_for(|active| !*active),
        )
        .await;
        throw_if_cancelled()?;
    }
    {
        let state = state(engine);
        let inner = state.inner.lock();
        if let (Some(_), Some(replaced)) = (&inner.login, &inner.replaced_session) {
            return Ok(replaced.clone());
        }
    }
    tokio::time::timeout(renewal_wait(engine), get_session(engine, log, false))
        .await
        .unwrap_or_else(|_| Err(CrawlError::new("Mini4k login is still running")))
}

async fn fetch_with_cookie_retry(
    engine: &Shared,
    options: Fetch<'_>,
) -> CrawlResult<(Resp, Option<Arc<Session>>)> {
    let Fetch {
        url,
        log,
        headers: custom_headers,
        timeout,
        mut retry_count,
        binary,
        search,
    } = options;

    let cookie_host = url_host_allowed_for_cookie(url);
    let mut session = match (cookie_host, search) {
        (false, _) => None,
        (true, true) => Some(search_session(engine, log).await?),
        (true, false) => Some(get_session(engine, log, false).await?),
    };
    let mut session_retry_count = 1;
    let state = state(engine);
    loop {
        throw_if_cancelled()?;
        let ua = session
            .as_ref()
            .map(|s| s.user_agent.clone())
            .unwrap_or_else(|| user_agent(engine, &state));
        let mut req = Req::get(url)
            .timeout(timeout)
            .header("User-Agent", ua)
            .headers(custom_headers.clone());
        if binary {
            req = req.text();
        }
        if let Some(cookie) = session
            .as_ref()
            .map(|s| s.cookie_header.clone())
            .filter(|c| !c.is_empty())
        {
            req = req.header("Cookie", cookie);
        }
        let current_session = || {
            session.as_ref().is_none_or(|s| {
                let inner = state.inner.lock();
                inner
                    .session
                    .iter()
                    .chain(&inner.replaced_session)
                    .any(|v| Arc::ptr_eq(v, s))
            })
        };
        if !current_session() {
            return Err(CrawlError::new(CHANGED));
        }
        let answer = send(engine, Some("Mini4k"), req, None).await;
        if !current_session() {
            return Err(CrawlError::new(CHANGED));
        }
        let failure = match answer {
            Ok(res) => {
                if session.is_some()
                    && (response_is_login_page(&res.url, url)
                        || looks_like_cloudflare_challenge(&res.text()))
                {
                    CrawlError::new("Session expired and login retry limit reached for Mini4k")
                } else {
                    return Ok((res, session));
                }
            }
            Err(err) => {
                if session.is_none() || !matches!(err.status, Some(401) | Some(403)) {
                    return Err(err);
                }
                err
            }
        };
        let Some(current) = session.clone() else {
            return Err(failure);
        };
        if current.cookie_header.is_empty() {
            state.inner.lock().needs_cookie_login = true;
        }
        let recovery = recover_session(
            engine,
            Some(&current),
            log,
            retry_count,
            session_retry_count,
        );
        let recovered = if search {
            let Ok(recovered) = tokio::time::timeout(renewal_wait(engine), recovery).await else {
                return Err(failure);
            };
            recovered?
        } else {
            recovery.await?
        };
        match recovered {
            None => return Err(failure),
            Some(recovered) => {
                session = Some(recovered.session);
                retry_count = recovered.retry_count;
                session_retry_count = recovered.session_retry_count;
            }
        }
    }
}

fn selector(css: &str) -> Selector {
    Selector::parse(css).unwrap_or_else(|_| Selector::parse("*:not(*)").expect("fallback selector"))
}

fn all_text(doc: &Html, css: &str) -> String {
    doc.select(&selector(css)).map(|e| text_of(&e)).collect()
}

struct TorrentPage {
    release_title: String,
    direct_hash: Option<String>,
    anonymous: bool,
    torrent_link: String,
    share_link: Option<String>,
}

fn named_drive(title: &str) -> Option<&'static str> {
    [
        ("夸克", "quark"),
        ("百度", "baidu"),
        ("迅雷", "xunlei"),
        ("阿里", "aliyun"),
        ("天翼", "tianyi"),
        ("UC", "uc"),
        ("123", "123"),
    ]
    .into_iter()
    .find(|(word, _)| title.contains(word))
    .map(|(_, id)| id)
}

fn pick_share_link(doc: &Html, title: &str) -> Option<String> {
    let shares: Vec<(String, String)> = doc
        .select(&selector(".buttons-group a[href]"))
        .filter_map(|el| {
            let href = el.value().attr("href")?.trim().to_string();
            let kind = crate::engine::native_shared::resources::kind::describe(&json!(href));
            (kind["kind"] == "cloud").then(|| {
                (
                    kind["provider"].as_str().unwrap_or("").to_string(),
                    kind["url"].as_str().unwrap_or(&href).to_string(),
                )
            })
        })
        .collect();
    let named = named_drive(title);
    shares
        .iter()
        .find(|(id, _)| id == "115")
        .or_else(|| named.and_then(|n| shares.iter().find(|(id, _)| id == n)))
        .or_else(|| shares.first())
        .map(|(_, url)| url.clone())
}

fn parse_torrent_page(html: &str) -> TorrentPage {
    let doc = Html::parse_document(html);
    let h1 = all_text(&doc, "h1").trim().to_string();
    let release_title = if !h1.is_empty() {
        h1
    } else {
        let title = all_text(&doc, ".title").trim().to_string();
        if !title.is_empty() {
            title
        } else {
            all_text(&doc, "title")
                .replacen("| Mini4k", "", 1)
                .trim()
                .to_string()
        }
    };
    let direct_hash = extract_magnet_hashes_from_html(html).into_iter().next();

    let anonymous = doc
        .select(&selector("body.role-anonymous"))
        .next()
        .is_some()
        || doc
            .select(&selector(r#"a[href^="/user/login"]"#))
            .any(|el| re!(r"(?i)下载|种子|torrent").is_match(&text_of(&el)));
    let mut torrent_link = String::new();
    for el in doc.select(&selector("a")) {
        let Some(href) = el.value().attr("href") else {
            continue;
        };
        if href.is_empty() {
            continue;
        }
        if href.contains(".torrent") || href.contains("/download/") {
            torrent_link = href.to_string();
        }
    }
    let share_link = pick_share_link(&doc, &release_title);
    TorrentPage {
        release_title,
        direct_hash,
        anonymous,
        torrent_link,
        share_link,
    }
}

enum Step {
    Done(String),
    Retry(u32, u32),
}

async fn resolve_step(
    engine: &Shared,
    tor_url: &str,
    log: &Log,
    retry_count: u32,
    session_retry_count: u32,
) -> CrawlResult<Option<Step>> {
    let recover_login_and_retry = |reason: &'static str, session: Option<Arc<Session>>| async move {
        log(&format!("Mini4k: {reason}"));
        match recover_session(
            engine,
            session.as_ref(),
            log,
            retry_count,
            session_retry_count,
        )
        .await?
        {
            None => Err(CrawlError::new(
                "Mini4k session expired and login retry limit reached",
            )),
            Some(recovered) => Ok(Some(Step::Retry(
                recovered.retry_count,
                recovered.session_retry_count,
            ))),
        }
    };

    let (tor_res, tor_session) = fetch_with_cookie_retry(engine, Fetch::new(tor_url, log)).await?;
    let page = parse_torrent_page(&tor_res.text());

    if let Some(hash) = page.direct_hash {
        return Ok(Some(Step::Done(magnet_from_hash(
            &hash,
            &page.release_title,
        ))));
    }

    if page.anonymous {
        return recover_login_and_retry(
            "Session is anonymous (download link points to login).",
            tor_session,
        )
        .await;
    }

    let mut torrent_link = page.torrent_link;
    if torrent_link.is_empty() {
        if let Some(share) = page.share_link {
            log(&format!(
                "Mini4k: no torrent for this release; using its cloud-drive share {share}"
            ));
            return Ok(Some(Step::Done(share)));
        }
        return Ok(None);
    }
    if !torrent_link.starts_with("http") && !torrent_link.starts_with("magnet:") {
        torrent_link = format!("{}{torrent_link}", base(engine));
    }
    if torrent_link.starts_with("magnet:") {
        return Ok(Some(Step::Done(torrent_link)));
    }

    let on_mini4k = url::Url::parse(&torrent_link)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| {
            ["mini4k.io", "mini4k.com"]
                .iter()
                .any(|h| host == *h || host.ends_with(&format!(".{h}")))
        });
    if !on_mini4k {
        return Err(CrawlError::new(
            "Mini4k listed a download on another site; it was not opened.",
        ));
    }

    let mut fetch = Fetch::new(&torrent_link, log);
    fetch.headers = vec![("Accept".into(), "application/x-bittorrent,*/*".into())];
    fetch.timeout = 30_000;
    fetch.binary = true;
    let (torrent_res, torrent_session) = fetch_with_cookie_retry(engine, fetch).await?;
    let buffer = &torrent_res.body[..];
    if buffer.is_empty() {
        return Err(CrawlError::new("Mini4k torrent download was empty"));
    }
    if is_mini4k_login_html(buffer) {
        return recover_login_and_retry("Torrent download returned a login page.", torrent_session)
            .await;
    }

    let (info_hash, _) =
        super::runtime::blocking(move || torrent_metadata(&torrent_res.body)).await?;
    Ok(Some(Step::Done(magnet_from_hash(
        &info_hash,
        &page.release_title,
    ))))
}

pub async fn resolve_magnet(
    engine: &Shared,
    tor_url: &str,
    log: Option<&Log>,
) -> CrawlResult<String> {
    tokio::time::timeout(
        std::time::Duration::from_secs(60),
        resolve_magnet_inner(engine, tor_url, log),
    )
    .await
    .unwrap_or_else(|_| {
        Err(CrawlError::new(
            "Mini4K release timed out. Try again later.",
        ))
    })
}

async fn resolve_magnet_inner(
    engine: &Shared,
    tor_url: &str,
    log: Option<&Log>,
) -> CrawlResult<String> {
    let log = log.cloned().unwrap_or_else(noop_log);
    let (mut retry_count, mut session_retry_count) = (1, 1);

    let mut depth = 0;
    loop {
        depth += 1;

        throw_if_cancelled()?;
        if state(engine).inner.lock().resolution_paused() {
            return Err(CrawlError::new(SIGN_IN_BLOCKED));
        }
        log(&format!("Resolving Mini4k magnet from {tor_url}..."));
        match resolve_step(engine, tor_url, &log, retry_count, session_retry_count).await {
            Ok(Some(Step::Done(magnet))) => return Ok(magnet),
            Ok(Some(Step::Retry(retry, session_retry))) => {
                retry_count = retry;
                session_retry_count = session_retry;
            }
            Ok(None) => {
                for _ in 1..depth {
                    log("Mini4k error resolving magnet: Mini4k did not provide a download link for this release.");
                }
                return Err(CrawlError::new(
                    "Mini4k did not provide a download link for this release.",
                ));
            }
            Err(err) => {
                let err = if matches!(err.status, Some(401 | 403)) {
                    if state(engine).inner.lock().resolution_paused() {
                        CrawlError::new(SIGN_IN_BLOCKED)
                    } else {
                        CrawlError::new(format!(
                            "Mini4K denied access to this release (HTTP {}).",
                            err.status.unwrap()
                        ))
                    }
                } else {
                    err
                };

                for _ in 0..depth {
                    log(&format!("Mini4k error resolving magnet: {}", err.message));
                }
                return Err(err);
            }
        }
    }
}

fn strip_year_brackets(value: &str) -> String {
    let s = re!(r"\s*[(\[【（]\s*(?:19|20)[0-9]{2}\s*[)\]】）]").replace_all(value, "");
    let s = re!(r"\s*[(\[【（][^)\]】）]{0,30}[)\]】）]").replace_all(&s, "");
    crate::engine::search::util::squash(&s)
}

fn parse_subject_links(doc: &Html) -> Vec<String> {
    let mut found = Vec::new();
    let is_subject = |href: &str| href.starts_with("/movies/") || href.starts_with("/shows/");

    for el in doc.select(&selector(".view-solr9-search .views-row a")) {
        if let Some(href) = el.value().attr("href").filter(|h| is_subject(h)) {
            found.push(href.to_string());
        }
    }

    if found.is_empty() {
        for el in doc.select(&selector("a")) {
            if let Some(href) = el
                .value()
                .attr("href")
                .filter(|h| is_subject(h) && re!(r"/[0-9]+$").is_match(h))
            {
                found.push(href.to_string());
            }
        }
    }
    found
}

fn page_is_signed_out(html: &str) -> bool {
    Html::parse_document(html)
        .select(&selector("body.role-anonymous"))
        .next()
        .is_some()
}

async fn fetch_subject_links(
    engine: &Shared,
    kw: &str,
    log: &Log,
) -> CrawlResult<(Vec<String>, Option<Arc<Session>>)> {
    let search_url = format!("{}/search?text={}", base(engine), encode_uri_component(kw));
    let mut fetch = Fetch::new(&search_url, log);
    fetch.timeout = 12_000;
    fetch.search = true;
    let (res, session) = fetch_with_cookie_retry(engine, fetch).await?;
    let html = res.text();
    super::runtime::blocking(move || {
        let doc = Html::parse_document(&html);
        let links = parse_subject_links(&doc);
        let signed_out = doc
            .select(&selector("body.role-anonymous"))
            .next()
            .is_some();
        if links.is_empty()
            && doc
                .select(&selector(".view-solr9-search, .view-empty"))
                .next()
                .is_none()
            && !re!(r"(?i)no results|没有找到|未找到相关|没有相关").is_match(&html)
        {
            return Err(CrawlError::new("Unrecognized Mini4K search layout.").code("TBOT_LAYOUT"));
        }
        Ok((links, session.filter(|_| signed_out)))
    })
    .await
}

fn renew_signed_out_login(
    engine: &Shared,
    signed_out: &Arc<Session>,
    log: &Log,
) -> Option<LoginFuture> {
    if !crate::engine::browser::mini4k::saved_login_usable(engine) {
        return None;
    }
    enum Next {
        Running(LoginFuture),
        Renewed,
        Missed,
        Started(LoginFuture),
    }
    let current = state(engine);
    let rev = revision(&current);
    let next = {
        let mut inner = current.inner.lock();
        if let Some(login) = inner.login.clone() {
            Next::Running(login)
        } else if inner
            .session
            .as_ref()
            .is_some_and(|session| !Arc::ptr_eq(session, signed_out))
        {
            Next::Renewed
        } else if inner.recent_login_failure() {
            Next::Missed
        } else {
            inner.replaced_session = inner.session.take().or_else(|| Some(signed_out.clone()));
            Next::Started(start_login(engine, &current, &mut inner, log, true, None))
        }
    };
    match next {
        Next::Running(login) => {
            log("Mini4k: Signed out; the login is still renewing, so releases will resolve one by one.");
            Some(login)
        }
        Next::Renewed => None,
        Next::Missed => {
            log("Mini4k: Signed out; the last login renewal did not finish, so releases will resolve one by one.");
            None
        }
        Next::Started(login) => {
            log("Mini4k: Signed out; renewing the login in the background. Releases read meanwhile resolve one by one.");
            let (watched, log) = (login.clone(), log.clone());
            tokio::spawn(async move {
                if let Err(err) = watched.await {
                    log(&format!(
                        "Mini4k: Login renewal failed ({}); releases will resolve one by one.",
                        err.message
                    ));

                    let mut inner = current.inner.lock();
                    if rev == revision(&current) {
                        inner.renewal_missed = Some(std::time::Instant::now());
                    }
                }
            });
            Some(login)
        }
    }
}

fn renewal_wait(engine: &Shared) -> std::time::Duration {
    let _ = engine;
    std::time::Duration::from_secs(20)
}
const RENEWAL_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(10 * 60);

const PREPARE_EVERY: std::time::Duration = std::time::Duration::from_secs(10 * 60);

#[derive(Default)]
struct Prepared(Mutex<Option<std::time::Instant>>);

pub async fn prepare(engine: &Shared, log: &Log) {
    if !crate::engine::browser::mini4k::saved_login_usable(engine)
        || waf::is_waf_cooldown("Mini4k", &**log)
    {
        return;
    }
    {
        let prepared = engine.ext(Prepared::default);
        let mut last = prepared.0.lock();
        if last.is_some_and(|at| at.elapsed() < PREPARE_EVERY) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    let home = format!("{}/", base(engine));
    let mut fetch = Fetch::new(&home, log);
    fetch.timeout = 12_000;
    match fetch_with_cookie_retry(engine, fetch).await {
        Ok((res, Some(session))) if page_is_signed_out(&res.text()) => {
            if let Some(login) = renew_signed_out_login(engine, &session, log) {
                let _ = tokio::time::timeout(renewal_wait(engine), login).await;
            }
        }
        Ok(_) => {}

        Err(err) => log(&format!(
            "Mini4k: Login check before the search failed: {}",
            err.message
        )),
    }
}

#[derive(Clone)]
struct SubjectTorrent {
    title: String,
    size: (i64, String),
    magnet: String,
    is_show: bool,

    page: String,
}

#[derive(Clone)]
struct SubjectResult {
    subject: Row,
    torrents: Vec<SubjectTorrent>,
}

fn subject_rows(torrents: &[SubjectTorrent], seen: &mut HashSet<String>) -> Vec<Row> {
    torrents
        .iter()
        .filter_map(|t| {
            let hash = crate::engine::search::crawl_utils::magnet_btih(&t.magnet);
            if hash.is_none() && !t.magnet.starts_with("pending:mini4k:") {
                return None;
            }
            if !seen.insert(hash.as_ref().unwrap_or(&t.magnet).clone()) {
                return None;
            }
            let mut row = Row::new();
            row.insert("title".into(), json!(t.title));
            row.insert(
                "info_hash".into(),
                hash.map(Value::from).unwrap_or(Value::Null),
            );
            row.insert("magnet_link".into(), json!(t.magnet));
            row.insert(
                "torrent_path".into(),
                json!(t.magnet.strip_prefix("pending:mini4k:").unwrap_or("")),
            );
            row.insert("size_bytes".into(), json!(t.size.0));
            row.insert("size_text".into(), json!(t.size.1));
            row.insert("seeders".into(), json!(50));
            row.insert("leechers".into(), json!(0));
            row.insert(
                "category".into(),
                json!(if t.is_show { "TV Shows" } else { "Movies" }),
            );
            row.insert("source".into(), json!("Mini4k"));
            row.insert("published_date".into(), Value::Null);
            Some(row)
        })
        .collect()
}

async fn absorb_pending_rows(engine: &Shared, torrents: &[SubjectTorrent], log: &Log) {
    let ready: Vec<&SubjectTorrent> = torrents
        .iter()
        .filter(|t| t.magnet.starts_with("magnet:") && !t.page.is_empty())
        .collect();
    for chunk in ready.chunks(400) {
        let marks = vec!["?"; chunk.len()].join(",");
        let links: Vec<Value> = chunk
            .iter()
            .map(|t| json!(format!("pending:mini4k:{}", t.page)))
            .collect();
        let rows = match engine
            .db
            .all(
                &format!("SELECT id, magnet_link FROM torrents WHERE magnet_link IN ({marks})"),
                links,
            )
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                return log(&format!(
                    "Mini4k: Looking up earlier pending rows failed: {error}"
                ))
            }
        };
        for row in rows {
            let (Some(id), Some(link)) = (
                row.get("id").and_then(Value::as_i64),
                row.get("magnet_link").and_then(Value::as_str),
            ) else {
                continue;
            };
            let Some(release) = chunk
                .iter()
                .find(|t| link.strip_prefix("pending:mini4k:") == Some(t.page.as_str()))
            else {
                continue;
            };
            let Some(hash) = crate::engine::search::crawl_utils::magnet_btih(&release.magnet)
            else {
                continue;
            };
            if let Err(error) = crate::engine::search::library::links::promote_pending_torrent(
                engine,
                id,
                release.magnet.clone(),
                hash,
                release.size.0 as f64,
            )
            .await
            {
                log(&format!(
                    "Mini4k: Giving an earlier pending row its magnet failed: {error}"
                ));
            }
        }
    }
}

fn parse_subject_page(sub_url: &str, html: &str) -> SubjectResult {
    let doc = Html::parse_document(html);
    let is_show = sub_url.contains("/shows/");
    let h1 = doc
        .select(&selector("h1"))
        .next()
        .map(|e| text_of(&e))
        .unwrap_or_default();
    let subject_title = if !h1.is_empty() {
        h1
    } else {
        all_text(&doc, "title").replacen("| Mini4k", "", 1)
    }
    .trim()
    .to_string();

    let (a_sel, size_sel, magnet_sel, copy_sel) = (
        selector(r#"a[href*="/torrents/"]"#),
        selector(".views-field-nothing"),
        selector(".magnet-link"),
        selector(".copy-link"),
    );
    let link_of = |el: Option<ElementRef>| -> String {
        el.map(|e| {
            e.value()
                .attr("data-link")
                .filter(|v| !v.is_empty())
                .or_else(|| e.value().attr("data-clipboard-text"))
                .unwrap_or("")
                .to_string()
        })
        .unwrap_or_default()
    };
    let mut torrents: Vec<SubjectTorrent> = Vec::new();
    let mut seen_magnets = HashSet::new();
    for tr in doc.select(&selector("tr")) {
        let Some(a_title) = tr.select(&a_sel).next() else {
            continue;
        };
        let href = a_title.value().attr("href").unwrap_or("");
        let torrent_path = href
            .split('?')
            .next()
            .unwrap_or("")
            .split('#')
            .next()
            .unwrap_or("")
            .to_string();
        if !re!(r"/torrents/[0-9]+$").is_match(&torrent_path) {
            continue;
        }

        let raw_title = a_title
            .value()
            .attr("title")
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| text_of(&a_title));
        let title = [raw_title.trim(), subject_title.as_str(), "Mini4K release"]
            .into_iter()
            .find(|t| !t.is_empty())
            .unwrap_or("")
            .to_string();

        let size_text = tr
            .select(&size_sel)
            .next()
            .map(|e| text_of(&e).trim().to_string())
            .unwrap_or_else(|| "Unknown".into());
        let size = parse_bugu_size(&size_text);
        if size.0 == 0 {
            continue;
        }

        let mut magnet = link_of(tr.select(&magnet_sel).next());
        if magnet.is_empty() {
            magnet = link_of(tr.select(&copy_sel).next());
        }
        magnet = magnet.replace("&amp;", "&");

        if magnet.is_empty() {
            magnet = format!("pending:mini4k:{torrent_path}");
        }

        if seen_magnets.insert(magnet.clone()) {
            torrents.push(SubjectTorrent {
                title,
                size,
                magnet,
                is_show,
                page: torrent_path.clone(),
            });
        }
    }

    let mut subject = Row::new();
    subject.insert("subject_url".into(), json!(sub_url));
    subject.insert("subject_title".into(), json!(subject_title));
    subject.insert(
        "subject_type".into(),
        json!(if is_show { "TV Shows" } else { "Movies" }),
    );
    SubjectResult { subject, torrents }
}

pub async fn search(
    engine: &Shared,
    keywords: &[String],
    imdb_id: Option<&str>,
    log: &Log,
) -> CrawlResult<usize> {
    if let Some(err) = waf::cooldown_error("Mini4k", &**log) {
        return Err(err);
    }
    log(&format!(
        "Querying Mini4k search for \"{}\"...",
        keywords.join(",")
    ));
    match search_inner(engine, keywords, imdb_id, log).await {
        Ok(saved) => Ok(saved),
        Err(err) => {
            waf::check_waf_response("Mini4k", &err.message, &**log);
            log(&format!("Mini4k on-demand search failed: {}", err.message));
            Err(err)
        }
    }
}

fn planned_subjects(mut links: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    links.retain(|link| seen.insert(link.clone()));
    if links.len() > 10 {
        note_partial("Checked the first 10 matching Mini4K titles.");
    }
    links.truncate(10);
    links
}

const KNOWN_SUBJECTS_KEY: &str = "mini4k_imdb_subjects";
const KNOWN_SUBJECTS_MAX: usize = 500;

type SubjectIndex = Vec<(String, Vec<String>)>;
#[derive(Default)]
struct KnownSubjects(tokio::sync::OnceCell<Mutex<SubjectIndex>>);

async fn known_subject_list(engine: &Shared) -> Arc<KnownSubjects> {
    let known = engine.ext(KnownSubjects::default);
    known
        .0
        .get_or_init(|| async {
            let saved = engine
                .db
                .get_setting(KNOWN_SUBJECTS_KEY)
                .await
                .ok()
                .flatten();
            Mutex::new(
                saved
                    .and_then(|text| serde_json::from_str(&text).ok())
                    .unwrap_or_default(),
            )
        })
        .await;
    known
}

async fn known_subjects(engine: &Shared, imdb: &str) -> Vec<String> {
    let known = known_subject_list(engine).await;
    let list = known.0.get().expect("loaded").lock();
    list.iter()
        .find(|(id, _)| id == imdb)
        .map(|(_, links)| links.clone())
        .unwrap_or_default()
}

async fn remember_subjects(engine: &Shared, imdb: &str, links: &[String]) {
    let known = known_subject_list(engine).await;
    let text = {
        let mut list = known.0.get().expect("loaded").lock();
        list.retain(|(id, _)| id != imdb);
        list.push((imdb.to_string(), links.to_vec()));
        let extra = list.len().saturating_sub(KNOWN_SUBJECTS_MAX);
        list.drain(..extra);
        serde_json::to_string(&*list).unwrap_or_default()
    };

    if throw_if_cancelled().is_ok() {
        let _ = engine.db.save_setting(KNOWN_SUBJECTS_KEY, &text).await;
    }
}

async fn search_inner(
    engine: &Shared,
    base_keywords: &[String],
    imdb_id: Option<&str>,
    log: &Log,
) -> CrawlResult<usize> {
    if let Some(imdb) = imdb_id
        .map(str::trim)
        .filter(|id| re!(r"^tt[0-9]{7,}$").is_match(id))
    {
        log(&format!("Mini4k: Looking up IMDb {imdb}."));

        let known = planned_subjects(known_subjects(engine, imdb).await);
        let (looked_up, early_saved, early) = if known.is_empty() {
            (fetch_subject_links(engine, imdb, log).await, None, None)
        } else {
            let (page0_tx, page0_rx) = tokio::sync::oneshot::channel::<SubjectResult>();
            let lookup_and_early = async {
                let looked_up = fetch_subject_links(engine, imdb, log).await;
                let early_saved = if let Ok((ref links, ref signed_out)) = looked_up {
                    let planned = planned_subjects(links.clone());
                    if !planned.is_empty() && planned == known {
                        if let Some(session) = signed_out {
                            let _ = renew_signed_out_login(engine, session, log);
                        }
                        if let Ok(page0) = page0_rx.await {
                            Some(publish_first_subject(engine, &page0, log).await)
                        } else {
                            Some(Ok(Published::default()))
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                (looked_up, early_saved)
            };
            let ((looked_up, early_saved), early) = tokio::join!(
                lookup_and_early,
                fetch_subjects_buffered(engine, known.clone(), Some(page0_tx), log)
            );
            (looked_up, early_saved, Some(early))
        };
        match looked_up {
            Ok((links, signed_out)) => {
                if !links.is_empty() {
                    let links = planned_subjects(links);
                    let found = match early {
                        Some(early) if links == known => {
                            let early_count = early_saved.transpose()?.unwrap_or_default();
                            let results: Vec<CrawlResult<SubjectResult>> =
                                early.into_iter().map(|(_, res)| res).collect();
                            commit_subject_results(engine, results, early_count, log).await
                        }
                        other => {
                            remember_subjects(engine, imdb, &links).await;
                            let prefetched: HashMap<String, SubjectResult> = other
                                .unwrap_or_default()
                                .into_iter()
                                .filter_map(|(link, res)| {
                                    res.ok()
                                        .filter(|_| links.contains(&link))
                                        .map(|parsed| (link, parsed))
                                })
                                .collect();
                            search_subjects_with_prefetched(
                                engine, links, signed_out, prefetched, log,
                            )
                            .await
                        }
                    };
                    let (saved, has_releases) = found?;

                    if has_releases {
                        return Ok(saved);
                    }
                }
                log("Mini4k: No releases found by IMDb; falling back to title search.");
            }
            Err(error) => {
                throw_if_cancelled()?;
                if crate::engine::search::scheduler::is_rate_limit_error(&error)
                    || error.status == Some(403)
                    || error.code_is("TBOT_CANCELLED")
                    || error.code_is("ABORT_ERR")
                    || error.message == CHANGED
                {
                    return Err(error);
                }
                log(&format!(
                    "Mini4k: IMDb lookup failed ({}); falling back to title search.",
                    error.message
                ));
            }
        }
    }
    throw_if_cancelled()?;
    let mut keywords: Vec<String> = Vec::new();
    let mut seen_keywords: HashSet<String> = HashSet::new();
    for kw in base_keywords {
        let stripped = strip_year_brackets(kw);
        let k = if stripped.encode_utf16().count() >= 2 {
            stripped
        } else {
            kw.trim().to_string()
        };
        let lc = k.to_lowercase();
        if k.encode_utf16().count() >= 2 && seen_keywords.insert(lc) {
            keywords.push(k);
        }
    }

    let settled = futures::future::join_all(
        keywords
            .iter()
            .map(|kw| fetch_subject_links(engine, kw, log)),
    )
    .await;
    let mut all_links: Vec<String> = Vec::new();
    let mut errors: Vec<CrawlError> = Vec::new();
    let mut signed_out: Option<Arc<Session>> = None;
    for result in settled {
        match result {
            Ok((links, anonymous)) => {
                signed_out = signed_out.or(anonymous);
                for link in links {
                    if !all_links.contains(&link) {
                        all_links.push(link);
                    }
                }
            }
            Err(err) => errors.push(err),
        }
    }
    if all_links.is_empty() {
        if let Some(first) = errors.first() {
            return Err(first.clone());
        }
    }
    if !errors.is_empty() {
        note_partial("Some Mini4K title searches failed.");
    }
    for err in &errors {
        log(&format!("Mini4k keyword search failed: {}", err.message));
    }

    search_subjects(engine, all_links, signed_out, log)
        .await
        .map(|(saved, _)| saved)
}

async fn fetch_one_subject(engine: &Shared, link: &str, log: &Log) -> CrawlResult<SubjectResult> {
    let sub_url = if link.starts_with("http") {
        link.to_string()
    } else {
        format!("{}{link}", base(engine))
    };
    let mut fetch = Fetch::new(&sub_url, log);
    fetch.timeout = 12_000;
    fetch.search = true;
    match fetch_with_cookie_retry(engine, fetch).await {
        Ok((res, _)) => {
            let parsed =
                super::runtime::blocking(move || Ok(parse_subject_page(&sub_url, &res.text())))
                    .await?;
            Ok(parsed)
        }
        Err(err) => {
            log(&format!(
                "Mini4k error fetching subject {sub_url}: {}",
                err.message
            ));
            Err(err)
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Published {
    inserted: usize,
    stored: bool,
    linked: bool,
}

async fn publish_first_subject(
    engine: &Shared,
    parsed: &SubjectResult,
    log: &Log,
) -> CrawlResult<Published> {
    throw_if_cancelled()?;
    absorb_pending_rows(engine, &parsed.torrents, log).await;
    let rows = subject_rows(&parsed.torrents, &mut HashSet::new());
    if rows.is_empty() {
        return Ok(Published::default());
    }
    let inserted = save_torrents(engine, rows.clone())
        .await
        .map_err(|e| CrawlError::new(e).code("MINI4K_SAVE_FAILED"))?;
    throw_if_cancelled()?;
    let linked =
        subjects::save_subject_torrents_batch(engine, vec![(parsed.subject.clone(), rows)])
            .await
            .is_ok();
    Ok(Published {
        inserted,
        stored: true,
        linked,
    })
}

async fn fetch_subjects_buffered(
    engine: &Shared,
    all_links: Vec<String>,
    page0_tx: Option<tokio::sync::oneshot::Sender<SubjectResult>>,
    log: &Log,
) -> Vec<(String, CrawlResult<SubjectResult>)> {
    let all_links = planned_subjects(all_links);
    if all_links.is_empty() {
        return Vec::new();
    }
    let page0_tx = Arc::new(Mutex::new(page0_tx));
    let tasks: Vec<_> = all_links
        .into_iter()
        .enumerate()
        .map(|(index, link)| {
            let engine = engine.clone();
            let log = log.clone();
            let page0_tx = page0_tx.clone();
            move || async move {
                let result = fetch_one_subject(&engine, &link, &log).await;
                if index == 0 {
                    if let Ok(ref parsed) = result {
                        if let Some(tx) = page0_tx.lock().take() {
                            let _ = tx.send(parsed.clone());
                        }
                    }
                }
                (link, result)
            }
        })
        .collect();
    limit_concurrency_with_pacing(tasks, 5, 100).await
}

async fn search_subjects(
    engine: &Shared,
    all_links: Vec<String>,
    signed_out: Option<Arc<Session>>,
    log: &Log,
) -> CrawlResult<(usize, bool)> {
    search_subjects_with_prefetched(engine, all_links, signed_out, HashMap::new(), log).await
}

async fn search_subjects_with_prefetched(
    engine: &Shared,
    mut all_links: Vec<String>,
    signed_out: Option<Arc<Session>>,
    mut prefetched: HashMap<String, SubjectResult>,
    log: &Log,
) -> CrawlResult<(usize, bool)> {
    all_links = planned_subjects(all_links);
    if all_links.is_empty() {
        return Ok((0, false));
    }
    if let Some(session) = signed_out {
        let _ = renew_signed_out_login(engine, &session, log);
    }

    log(&format!(
        "Mini4k search: Found {} subject links. Parsing concurrently with pacing...",
        all_links.len()
    ));

    let early_saved = Arc::new(Mutex::new(Published::default()));
    let tasks: Vec<_> = all_links
        .into_iter()
        .enumerate()
        .map(|(index, link)| {
            let engine = engine.clone();
            let log = log.clone();
            let early_saved = early_saved.clone();
            let buffered = prefetched.remove(&link);
            move || async move {
                let parsed = match buffered {
                    Some(parsed) => parsed,
                    None => fetch_one_subject(&engine, &link, &log).await?,
                };

                if index == 0 {
                    let saved = publish_first_subject(&engine, &parsed, &log).await?;
                    *early_saved.lock() = saved;
                }
                Ok(parsed)
            }
        })
        .collect();
    let subject_results = limit_concurrency_with_pacing(tasks, 5, 100).await;
    let published = *early_saved.lock();
    commit_subject_results(engine, subject_results, published, log).await
}

async fn commit_subject_results(
    engine: &Shared,
    subject_results: Vec<CrawlResult<SubjectResult>>,
    early_saved: Published,
    log: &Log,
) -> CrawlResult<(usize, bool)> {
    throw_if_cancelled()?;
    if let Some(error) = subject_results
        .iter()
        .find_map(|r| r.as_ref().err().filter(|e| e.code_is("MINI4K_SAVE_FAILED")))
    {
        return Err(error.clone());
    }

    if subject_results.iter().all(Result::is_err) {
        if let Some(Err(first)) = subject_results.into_iter().next() {
            return Err(first);
        }
        return Ok((0, false));
    }

    if subject_results.iter().any(Result::is_err) {
        note_partial("Some Mini4K title pages failed.");
    }
    let limit = subject_results
        .iter()
        .filter_map(|r| r.as_ref().err())
        .find(|e| crate::engine::search::scheduler::is_rate_limit_error(e))
        .cloned();
    let mut save = Vec::new();
    let mut link = Vec::new();
    let mut seen = HashSet::new();
    for (index, result) in subject_results.into_iter().enumerate() {
        let Ok(result) = result else { continue };
        let already_stored = index == 0 && early_saved.stored;
        if !already_stored {
            absorb_pending_rows(engine, &result.torrents, log).await;
        }
        let rows = subject_rows(&result.torrents, &mut HashSet::new());
        if rows.is_empty() {
            continue;
        }
        for row in &rows {
            let key = row
                .get("info_hash")
                .and_then(Value::as_str)
                .or_else(|| row["magnet_link"].as_str())
                .unwrap_or_default();
            if seen.insert(key.to_owned()) && !already_stored {
                save.push(row.clone());
            }
        }
        // A successful upsert may have inserted zero rows. A failed link still
        // needs a retry even if the release itself is already in the library.
        if !already_stored || !early_saved.linked {
            link.push((result.subject, rows));
        }
    }
    throw_if_cancelled()?;
    let inserted =
        early_saved.inserted + save_torrents(engine, save).await.map_err(CrawlError::new)?;
    throw_if_cancelled()?;
    if !link.is_empty()
        && subjects::save_subject_torrents_batch(engine, link)
            .await
            .is_err()
    {
        note_partial("Releases were stored but could not be linked to their Mini4K titles.");
    }
    if let Some(err) = limit {
        return Err(err);
    }
    Ok((inserted, !seen.is_empty()))
}

#[cfg(test)]
mod session_tests {
    use super::*;
    #[test]
    fn subject_hashes_are_normalized_before_deduplication() {
        let b32 = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let hash = tbot_native_shared::resources::identity::normalize_btih(b32).unwrap();
        let items = [
            b32.to_owned(),
            hash.clone(),
            "a".repeat(35),
            format!("{hash}Z"),
        ]
        .map(|id| SubjectTorrent {
            magnet: format!("magnet:?dn=Test&xt=urn:btih:{id}"),
            title: "Test".into(),
            size: (5, "5 B".into()),
            page: String::new(),
            is_show: false,
        });
        let rows = subject_rows(&items, &mut HashSet::new());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["info_hash"], hash);
    }
    #[tokio::test]
    async fn verified_replacement_and_clear_retire_old_state() {
        let engine = crate::engine::fixture::engine().await;
        let st = state(&engine);
        mark_renewing(&engine, true);
        let log: Log = Arc::new(|_| {});
        let pending = search_session(&engine, &log);
        tokio::pin!(pending);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), &mut pending)
                .await
                .is_err()
        );
        apply_verified_session(&engine, "SESS=old".into(), Some("test".into())).unwrap();
        assert_eq!(pending.await.unwrap().cookie_header, "SESS=old");
        let rev = revision(&st);
        assert!(apply_verified_session(&engine, String::new(), None).is_err());
        assert_eq!(revision(&st), rev);
        assert_eq!(
            std::fs::read_to_string(cookie_file(&engine)).unwrap(),
            "SESS=old"
        );
        apply_verified_session(&engine, "SESS=replacement".into(), None).unwrap();
        assert_ne!(revision(&st), rev);
        clear_session(&engine).unwrap();
        assert!(st.inner.lock().session.is_none());
        assert!(!cookie_file(&engine).exists() && !ua_file(&engine).exists());
        crate::engine::fixture::close(engine.clone()).await;
    }
}
