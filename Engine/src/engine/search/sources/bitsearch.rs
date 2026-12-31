use super::runtime::{attach_activity, row_of};
use crate::engine::search::crawl_utils::guess_category;
use crate::engine::search::http::{self, axios_config_headers, Req, Resp};
use crate::engine::search::library::write::save_torrents;
use crate::engine::search::task::{throw_if_cancelled, CrawlError, CrawlResult, Signal};
use crate::engine::search::util::{
    encode_uri_component, format_bytes, int_or_zero, iso, js_string, now_ms, number_or_zero,
    parse_date, truthy,
};
use crate::engine::search::{Log, ReportFn};
use crate::engine::Shared;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

mod website;

pub const SOURCE: &str = "BitSearch API";
pub const ACCOUNT_QUOTA_CODE: &str = "TBOT_BITSEARCH_ACCOUNT_QUOTA";
const BOTH_UNAVAILABLE_CODE: &str = "TBOT_BITSEARCH_BOTH_UNAVAILABLE";
pub const TIMEOUT_MS: u64 = 12_000;
const ATTEMPT_TIMEOUT_MS: u64 = 3_500;
const WEBSITE_HEDGE_DELAY_MS: u64 = 1_500;
const MAX_ATTEMPTS: u32 = 3;
const MIN_ATTEMPT_MS: u64 = 2_000;

fn retry_pause_ms() -> u64 {
    if cfg!(test) && std::env::var_os("TBOT_BITSEARCH_PROBE_QUERIES").is_none() {
        20
    } else {
        1_000
    }
}
const WEBSITE_TIMEOUT_MS: u64 = 3_500;

fn outage_grace_ms() -> u64 {
    if cfg!(test) && std::env::var_os("TBOT_BITSEARCH_PROBE_QUERIES").is_none() {
        300
    } else {
        3_000
    }
}

struct Outage(tokio::sync::watch::Sender<Option<tokio::time::Instant>>);

impl Outage {
    fn new() -> Self {
        Self(tokio::sync::watch::channel(None).0)
    }

    fn note(&self) {
        self.0.send_if_modified(|seen| {
            seen.is_none() && {
                *seen = Some(tokio::time::Instant::now());
                true
            }
        });
    }

    fn note_error(&self, err: &CrawlError) {
        if server_error(err).is_some() || err.code_is("TBOT_BITSEARCH_UNAVAILABLE") {
            self.note();
        }
    }

    fn seen(&self) -> bool {
        self.0.borrow().is_some()
    }

    async fn limit<T>(
        &self,
        request: impl std::future::Future<Output = CrawlResult<T>>,
    ) -> CrawlResult<T> {
        let started = tokio::time::Instant::now();
        let mut updates = self.0.subscribe();
        let cut = async {
            let seen = loop {
                if let Some(seen) = *updates.borrow_and_update() {
                    break seen;
                }
                if updates.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            };
            tokio::time::sleep_until(
                seen.max(started) + std::time::Duration::from_millis(outage_grace_ms()),
            )
            .await;
        };
        tokio::select! {
            result = request => result,
            _ = cut => Err(CrawlError::new(format!("timeout of {}ms exceeded; BitSearch's server was already returning errors", started.elapsed().as_millis())).code("ECONNABORTED")),
        }
    }
}

fn server_error(err: &CrawlError) -> Option<u16> {
    err.status.filter(|status| (500..600).contains(status))
}

const SHORT_RETRY_MAX_MS: i64 = 5_000;
const HOST_BACKOFF_MS: i64 = 20_000;
const OUTAGE_BACKOFF_MS: i64 = 60_000;
const BOTH_UNAVAILABLE_BACKOFF_MS: i64 = 5 * 60 * 1000;
const QUOTA_LOOKAHEAD_MS: i64 = 10 * 60 * 1000;
const HEADERLESS_RETRY_MS: i64 = 2_000;
const STREAK_WINDOW_MS: i64 = 60 * 1000;
const OUTAGE_STATUSES: [u16; 6] = [503, 520, 521, 522, 523, 524];

#[derive(Default)]
struct State {
    quotas: HashMap<String, Quota>,
    host_blocked_until: i64,
    host_message: String,
    host_rate_limited: bool,
    both_unavailable_until: i64,
    both_unavailable_message: String,
    streak_500: u32,
    window_started: i64,
}

#[derive(Default)]
struct Quota {
    until: i64,
    message: String,
}

static STATE: Lazy<Mutex<HashMap<String, State>>> = Lazy::new(|| Mutex::new(HashMap::new()));

fn api_base(engine: &Shared) -> String {
    engine
        .config
        .raw("SOLIDTORRENTS_API_BASE")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "https://bitsearch.eu".into())
}

fn origin(base: &str) -> String {
    url::Url::parse(&search_url(base, "", "seeders"))
        .expect("search_url always returns a valid URL")
        .origin()
        .ascii_serialization()
}

pub fn is_quota_blocked(engine: &Shared) -> bool {
    quota_reset_at(engine).is_some()
}

pub fn quota_reset_at(engine: &Shared) -> Option<String> {
    let api_key = crate::engine::credentials::value(engine, "bitsearch", "apiKey");
    let until = STATE
        .lock()
        .get(&origin(&api_base(engine)))
        .and_then(|s| s.quotas.get(&api_key))
        .map_or(0, |q| q.until);
    (until > now_ms()).then(|| iso(until))
}

fn rate_limited(message: String) -> CrawlError {
    CrawlError::new(message).rate_limited()
}

fn read_retry_after_ms(err: &CrawlError) -> i64 {
    let raw = match err.retry_after.clone().filter(|h| !h.is_empty()) {
        Some(h) => Value::String(h),
        None => err
            .data
            .as_deref()
            .and_then(|d| d.get("retry_after"))
            .cloned()
            .unwrap_or(Value::Null),
    };
    if raw.is_null() {
        return 0;
    }
    let n = crate::engine::search::util::number(Some(&raw));
    if n.is_finite() && n >= 0.0 {
        return (n * 1000.0) as i64;
    }
    match parse_date(&js_string(Some(&raw))) {
        Some(ms) => (ms - now_ms()).max(0),
        None => 0,
    }
}

pub struct Classified {
    pub quota: bool,
    pub until_ms: i64,
    pub reason: String,
}

fn classify_429_at(err: &CrawlError, now: i64) -> Option<Classified> {
    if err.status != Some(429) {
        return None;
    }
    let data = err.data_object();
    let text = |v: Option<&Value>| v.filter(|v| truthy(v)).map(|v| js_string(Some(v)));
    let limit_type = text(data.get("limit").and_then(|l| l.get("type")))
        .or_else(|| text(data.get("error")))
        .or_else(|| text(data.get("title")))
        .unwrap_or_default();
    let reset_ms = data
        .get("limit")
        .and_then(|l| l.get("resetAt"))
        .filter(|v| truthy(v))
        .and_then(|v| parse_date(&js_string(Some(v))));
    let retry_after = read_retry_after_ms(err);
    let quota = crate::re!(r"(?i)free_tier|free tier").is_match(&limit_type)
        || reset_ms.is_some_and(|r| r - now > QUOTA_LOOKAHEAD_MS);
    let reason = |fallback: &str| {
        text(data.get("error"))
            .or_else(|| text(data.get("title")))
            .unwrap_or_else(|| fallback.to_string())
    };
    if quota {
        return Some(Classified {
            quota: true,
            until_ms: reset_ms
                .filter(|r| *r > now)
                .unwrap_or(now + 30 * 60 * 1000),
            reason: reason("free tier limit"),
        });
    }
    if retry_after > SHORT_RETRY_MAX_MS {
        let until_ms = now
            .checked_add(retry_after)
            .filter(|ms| chrono::DateTime::from_timestamp_millis(*ms).is_some())
            .unwrap_or(now + HOST_BACKOFF_MS);
        return Some(Classified {
            quota: false,
            until_ms,
            reason: reason("rate limited"),
        });
    }
    let wait = if retry_after > 0 {
        retry_after
    } else {
        HEADERLESS_RETRY_MS
    };
    Some(Classified {
        quota: false,
        until_ms: now + wait,
        reason: reason("rate limited"),
    })
}

impl State {
    fn remember_quota(&mut self, api_key: &str, details: &Classified, now: i64) -> String {
        self.quotas.retain(|_, quota| quota.until > now);
        let quota = self.quotas.entry(api_key.to_string()).or_default();
        quota.until = quota.until.max(details.until_ms);
        quota.message = format!(
            "BitSearch API {}; retry after {}",
            details.reason,
            iso(quota.until)
        );
        quota.message.clone()
    }

    fn remember_host_backoff(&mut self, ms: i64, reason: &str, now: i64, limited: bool) -> String {
        self.host_rate_limited =
            limited || (self.host_blocked_until > now && self.host_rate_limited);
        self.host_blocked_until = self.host_blocked_until.max(now + ms);
        let next = if self.host_rate_limited {
            "retry after"
        } else {
            "next attempt after"
        };
        self.host_message = format!(
            "BitSearch {reason}; {next} {}",
            iso(self.host_blocked_until)
        );
        self.host_message.clone()
    }

    fn host_error(&self) -> CrawlError {
        if self.host_rate_limited {
            rate_limited(self.host_message.clone())
        } else {
            CrawlError::new(self.host_message.clone()).code("TBOT_BITSEARCH_UNAVAILABLE")
        }
    }

    fn note_500(&mut self, now: i64) {
        if self.window_started == 0 || now - self.window_started > STREAK_WINDOW_MS {
            self.window_started = now;
            self.streak_500 = 0;
        }
        self.streak_500 += 1;
        if self.streak_500 >= 2 {
            self.remember_host_backoff(HOST_BACKOFF_MS, "repeated HTTP 500", now, false);
        }
    }

    fn error_from_failure(&mut self, api_key: &str, err: CrawlError, now: i64) -> CrawlError {
        if let Some(c) = classify_429_at(&err, now) {
            if c.quota {
                return rate_limited(self.remember_quota(api_key, &c, now))
                    .code(ACCOUNT_QUOTA_CODE);
            }

            let ms = (c.until_ms - now).max(HOST_BACKOFF_MS);
            return rate_limited(self.remember_host_backoff(ms, &c.reason, now, true));
        }
        let status = err.status.unwrap_or(0);
        if OUTAGE_STATUSES.contains(&status) {
            self.remember_host_backoff(
                OUTAGE_BACKOFF_MS,
                &format!("unreachable (HTTP {status})"),
                now,
                false,
            );
            return self.host_error().status(status);
        }
        if (500..=599).contains(&status) {
            self.note_500(now);
            if self.host_blocked_until > now {
                return self.host_error().status(status);
            }
        }
        err
    }

    fn remember_both_unavailable(&mut self, ms: i64, reason: &str, now: i64) -> String {
        self.both_unavailable_until = self.both_unavailable_until.max(now + ms);
        self.both_unavailable_message = format!(
            "BitSearch unavailable: {reason}; next attempt after {}.",
            iso(self.both_unavailable_until)
        );
        self.both_unavailable_message.clone()
    }

    fn clear_outage_backoff(&mut self) {
        self.both_unavailable_until = 0;
        self.both_unavailable_message.clear();
        if !self.host_rate_limited {
            self.host_blocked_until = 0;
            self.host_message.clear();
        }
        self.streak_500 = 0;
    }

    fn available(&self, api_key: &str, now: i64) -> CrawlResult<()> {
        if let Some(quota) = self.quotas.get(api_key).filter(|q| q.until > now) {
            return Err(rate_limited(quota.message.clone()).code(ACCOUNT_QUOTA_CODE));
        }
        if self.both_unavailable_until > now {
            return Err(
                CrawlError::new(self.both_unavailable_message.clone()).code(BOTH_UNAVAILABLE_CODE),
            );
        }
        if self.host_blocked_until > now {
            return Err(self.host_error());
        }
        Ok(())
    }
}

fn error_from_failure(origin: &str, api_key: &str, err: CrawlError) -> CrawlError {
    if err.rate_limited {
        return err;
    }
    STATE
        .lock()
        .entry(origin.to_string())
        .or_default()
        .error_from_failure(api_key, err, now_ms())
}

fn assert_available(origin: &str, api_key: &str) -> CrawlResult<()> {
    STATE
        .lock()
        .get(origin)
        .map_or(Ok(()), |s| s.available(api_key, now_ms()))
}

pub fn clear_outage_backoff(engine: &Shared) {
    let host_origin = origin(&api_base(engine));
    if let Some(state) = STATE.lock().get_mut(&host_origin) {
        state.clear_outage_backoff();
    }
}

fn search_url(base: &str, keyword: &str, sort: &str) -> String {
    let mut url = url::Url::parse(base)
        .and_then(|b| b.join("/api/v1/search"))
        .unwrap_or_else(|_| {
            url::Url::parse("https://bitsearch.eu/api/v1/search").expect("static url")
        });

    url.query_pairs_mut()
        .append_pair("q", keyword)
        .append_pair("limit", "50")
        .append_pair("sort", sort);
    url.to_string()
}

fn quota_from_headers(
    remaining: Option<&str>,
    reset: Option<&str>,
    now: i64,
) -> Option<Classified> {
    if remaining?.trim().parse::<u64>().ok()? != 0 {
        return None;
    }
    let reset = reset?.trim();
    let until_ms = parse_date(reset).or_else(|| {
        reset.parse::<i64>().ok().and_then(|value| {
            if value < 1_000_000_000_000 {
                value.checked_mul(1000)
            } else {
                Some(value)
            }
        })
    })?;
    (until_ms > now && chrono::DateTime::from_timestamp_millis(until_ms).is_some()).then(|| {
        Classified {
            quota: true,
            until_ms,
            reason: "daily quota exhausted".into(),
        }
    })
}

fn direct_can_recover(err: &CrawlError) -> bool {
    !err.has_response
        && err.status.is_none()
        && !err.message.to_ascii_lowercase().contains("redirect")
        && matches!(
            err.code.as_deref(),
            Some(
                "ECONNRESET"
                    | "ECONNREFUSED"
                    | "ENOTFOUND"
                    | "EAI_AGAIN"
                    | "ERR_NETWORK"
                    | "EPROTO"
            )
        )
}

fn upstream_can_retry(err: &CrawlError) -> bool {
    !err.rate_limited && matches!(err.status, Some(500 | 502 | 503 | 504 | 520..=524))
}

fn finalize_both_failed(host_origin: &str, api_errors: bool, mut err: CrawlError) -> CrawlError {
    if let Some(failing) = both_failed(api_errors, &err) {
        STATE
            .lock()
            .entry(host_origin.to_string())
            .or_default()
            .remember_both_unavailable(BOTH_UNAVAILABLE_BACKOFF_MS, &failing, now_ms());
        err.message = format!("BitSearch unavailable: {failing}.");
    }
    err
}

pub async fn search_with_report(
    engine: &Shared,
    keyword: &str,
    log: &Log,
    report: Option<ReportFn>,
) -> CrawlResult<usize> {
    log(&format!("Querying BitSearch API for \"{keyword}\"..."));
    let host_origin = origin(&api_base(engine));
    let outage = Outage::new();
    let deadline =
        tokio::time::Instant::now() + std::time::Duration::from_millis(WEBSITE_TIMEOUT_MS);
    let api_fut = run(engine, keyword, log, report.clone(), &outage);
    tokio::pin!(api_fut);

    let early = tokio::select! {
        res = &mut api_fut => Some(res),
        _ = tokio::time::sleep(std::time::Duration::from_millis(WEBSITE_HEDGE_DELAY_MS)) => None,
    };

    let result = match early {
        Some(Ok(saved)) => Ok(saved),
        Some(Err(api_err)) => {
            if website::eligible(&api_err) {
                throw_if_cancelled()?;
                outage.note_error(&api_err);
                log("BitSearch API search unavailable; trying the public website.");
                let remaining = deadline
                    .saturating_duration_since(tokio::time::Instant::now())
                    .as_millis() as u64;
                website::search(
                    engine,
                    keyword,
                    log,
                    report,
                    &outage,
                    remaining.max(1_500),
                )
                .await
                .map_err(|err| finalize_both_failed(&host_origin, outage.seen(), err))
            } else {
                Err(api_err)
            }
        }
        None => {
            throw_if_cancelled()?;
            log("BitSearch API slow to respond; starting public website fallback in parallel.");
            let remaining = deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .as_millis() as u64;
            let web_fut = website::search(
                engine,
                keyword,
                log,
                report,
                &outage,
                remaining.max(1_000),
            );
            tokio::pin!(web_fut);

            enum First {
                Api(CrawlResult<usize>),
                Web(CrawlResult<usize>),
            }

            match tokio::select! {
                res = &mut api_fut => First::Api(res),
                res = &mut web_fut => First::Web(res),
            } {
                First::Api(Ok(saved)) | First::Web(Ok(saved)) => Ok(saved),
                First::Api(Err(api_err)) => {
                    if website::eligible(&api_err) {
                        outage.note_error(&api_err);
                        web_fut
                            .await
                            .map_err(|err| finalize_both_failed(&host_origin, outage.seen(), err))
                    } else {
                        Err(api_err)
                    }
                }
                First::Web(Err(web_err)) => match api_fut.await {
                    Ok(saved) => Ok(saved),
                    Err(api_err) if !website::eligible(&api_err) => Err(api_err),
                    Err(api_err) => {
                        outage.note_error(&api_err);
                        Err(finalize_both_failed(&host_origin, outage.seen(), web_err))
                    }
                },
            }
        }
    };
    if let Err(err) = &result {
        log(&format!("BitSearch API search failed: {}", err.message));
    }

    result
}

fn api_items(mut data: Value) -> CrawlResult<Vec<Value>> {
    if data["success"] == false || truthy(&data["error"]) {
        return Err(CrawlError::new("BitSearch API reported an error"));
    }
    match data.get_mut("results").map(Value::take) {
        Some(Value::Array(items)) => Ok(items),
        _ => Err(CrawlError::new("Invalid BitSearch API response")),
    }
}

fn both_failed(api_errors: bool, website: &CrawlError) -> Option<String> {
    let silent = crate::engine::search::scheduler::is_timeout_error(website);
    Some(match (api_errors, server_error(website)) {
        (true, Some(status)) => {
            format!("its API and website both returned server errors (HTTP {status})")
        }
        (false, Some(status)) => format!(
            "its API did not answer and its website returned a server error (HTTP {status})"
        ),
        (true, None) if silent => {
            "its API returned server errors and its website did not answer".into()
        }
        (false, None) if silent => "neither its API nor its website answered in time".into(),
        _ => return None,
    })
}

async fn run(
    engine: &Shared,
    keyword: &str,
    log: &Log,
    report: Option<ReportFn>,
    outage: &Outage,
) -> CrawlResult<usize> {
    let base = api_base(engine);
    let origin = origin(&base);
    let api_key = crate::engine::credentials::value(engine, "bitsearch", "apiKey");
    assert_available(&origin, &api_key)?;
    let mut headers = axios_config_headers();
    headers.retain(|(n, _)| n != "Origin" && n != "Referer");
    headers.push(("Origin".into(), base.clone()));
    headers.push(("Referer".into(), format!("{base}/")));
    if !api_key.is_empty() {
        headers.push(("x-api-key".into(), api_key.clone()));
    }

    let peers = Signal::new();
    let redirect_loop: Mutex<Option<CrawlError>> = Mutex::new(None);

    let endpoint = url::Url::parse(&search_url(&base, keyword, "seeders"))
        .map_err(|_| CrawlError::new("Invalid BitSearch URL"))?;
    let client = engine
        .net
        .bitsearch_client(&endpoint, !api_key.is_empty())
        .await
        .map_err(CrawlError::new)?;
    let client = &client;
    let futures = ["seeders", "size"].into_iter().map(|sort| {
        let url = search_url(&base, keyword, sort);
        let headers = headers.clone();
        let peers = peers.clone();
        let redirect_loop = &redirect_loop;
        let (origin, api_key) = (&origin, &api_key);
        async move {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(TIMEOUT_MS);
            let left = || deadline.saturating_duration_since(tokio::time::Instant::now()).as_millis() as u64;
            let mut transport_retried = false;
            for attempt_number in 1..=MAX_ATTEMPTS {
            peers.throw_if_aborted()?;
            let remaining = left();
                if remaining == 0 { return Err(CrawlError::new(format!("timeout of {TIMEOUT_MS}ms exceeded")).code("ECONNABORTED")); }
            let timeout = remaining.min(ATTEMPT_TIMEOUT_MS);
            let attempt = outage.limit(async {
                let parsed = url::Url::parse(&url).map_err(|_| CrawlError::new("Invalid URL"))?;

                let request = crate::engine::search::request_log::Request::start(&engine.diagnostics, SOURCE, &parsed, "GET", false);
                let response: Resp = match http::send_with(client, Req::get(url.clone()).headers(headers.clone()).timeout(timeout.max(1)).any_status(), parsed, Some(&peers)).await {
                    Ok(response) => response,
                    Err(err) => { if let Some(request)=request { request.finish(Err(&err)); } return Err(err); }
                };
                if (200..300).contains(&response.status) { if let Some(request)=request { request.finish(Ok((response.status, response.body.len()))); } } else { if let Some(request)=request { request.finish(Err(&http::status_error(&response))); } }
                if (500..600).contains(&response.status) { outage.note(); }
                let remaining = response.header("x-ratelimit-remaining");
                let reset = response.header("x-ratelimit-reset");
                let quota = quota_from_headers(remaining.as_deref(), reset.as_deref(), now_ms());
                if let Some(quota) = quota {
                    let error = rate_limited(STATE.lock().entry(origin.clone()).or_default().remember_quota(api_key, &quota, now_ms())).code(ACCOUNT_QUOTA_CODE);
                    peers.abort(error.clone());
                    if response.status == 429 { return Err(error.status(429)); }
                }
                if !(200..300).contains(&response.status) { return Err(http::status_error(&response)); }
                api_items(response.data())
            })
            .await;
            match attempt {
                Ok(response) => return Ok(response),
                Err(mut err) => {
                    if err.code_is("ERR_FR_TOO_MANY_REDIRECTS") || err.message.contains("TBOT_BITSEARCH_REDIRECT_LOOP") {

                        let loop_error = CrawlError::new("Bitsearch unavailable").code("TBOT_BITSEARCH_REDIRECT_LOOP");
                        redirect_loop.lock().get_or_insert(loop_error.clone());
                        peers.abort(loop_error.clone());
                        err = loop_error;
                    }
                    log(&format!("BitSearch API {sort} search failed: {}", err.message));
                    if err.status == Some(429) {
                        err = error_from_failure(origin, api_key, err);
                        peers.abort(err.clone());
                    }
                    if peers.aborted() || attempt_number == MAX_ATTEMPTS {
                        return Err(err);
                    }

                    let pause = http::HANDSHAKE_RETRY_PAUSE;
                    if !transport_retried && (http::is_dropped_handshake(&err) || direct_can_recover(&err)) && left() >= pause.as_millis() as u64 + MIN_ATTEMPT_MS {
                        transport_retried = true;
                        log(&format!("BitSearch API {sort}: temporary connection failure, retrying in {} ms.", pause.as_millis()));
                        crate::engine::search::task::guarded(Some(&peers), async {
                            tokio::time::sleep(pause).await;
                            Ok(())
                        }).await?;
                        continue;
                    }
                    let pause = retry_pause_ms();
                    if upstream_can_retry(&err) && left() >= pause + MIN_ATTEMPT_MS {
                        log(&format!("BitSearch API {sort}: BitSearch server error (HTTP {}); retrying in {pause} ms.", err.status_or_zero()));
                        crate::engine::search::task::guarded(Some(&peers), async {
                            tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
                            Ok(())
                        }).await?;
                        continue;
                    }
                    return Err(err);
                }
            }
            }
            unreachable!("the last attempt returns its result")
        }
    });

    let seen: Mutex<HashSet<String>> = Mutex::new(HashSet::new());
    let saving = ["seeders", "size"]
        .into_iter()
        .zip(futures)
        .map(|(sort, fetch)| {
            let (seen, redirect_loop) = (&seen, &redirect_loop);
            async move {
                let items = fetch.await?;

                if redirect_loop.lock().is_some() || throw_if_cancelled().is_err() {
                    return Ok(Ok(0));
                }
                Ok::<_, CrawlError>(
                    save_unique(engine, items, seen, log, &format!("{sort} sort")).await,
                )
            }
        });
    let responses = futures::future::join_all(saving).await;
    throw_if_cancelled()?;
    if let Some(err) = redirect_loop.lock().clone() {
        return Err(err);
    }
    let mut successes = Vec::new();
    let mut errors = Vec::new();
    for response in responses {
        match response {
            Ok(r) => successes.push(r),
            Err(e) => errors.push(e),
        }
    }
    if successes.is_empty() {
        let errors: Vec<_> = errors
            .into_iter()
            .map(|err| error_from_failure(&origin, &api_key, err))
            .collect();
        return Err(errors
            .iter()
            .find(|e| e.rate_limited)
            .or_else(|| {
                errors
                    .iter()
                    .find(|e| e.code_is("TBOT_BITSEARCH_UNAVAILABLE"))
            })
            .cloned()
            .or_else(|| errors.into_iter().next())
            .unwrap_or_else(|| CrawlError::new("BitSearch API search failed")));
    }

    if let Some(state) = STATE.lock().get_mut(&origin) {
        state.streak_500 = 0;
    }
    if let Some(report) = report {
        report(
            json!({"pagesRequested":2,"pagesFetched":successes.len(),"partial":!errors.is_empty(),
            "reason":if errors.is_empty(){String::new()}else{format!("{} of 2 API sorts failed.",errors.len())}}),
        );
    }
    successes.into_iter().sum()
}

async fn save_matches(
    engine: &Shared,
    successes: Vec<Vec<Value>>,
    log: &Log,
    how: &str,
) -> CrawlResult<usize> {
    save_unique(
        engine,
        successes.into_iter().flatten().collect(),
        &Mutex::new(HashSet::new()),
        log,
        how,
    )
    .await
}

async fn save_unique(
    engine: &Shared,
    items: Vec<Value>,
    seen: &Mutex<HashSet<String>>,
    log: &Log,
    how: &str,
) -> CrawlResult<usize> {
    let mut usable = 0;
    let supplied = items.len();
    let fresh: Vec<(Value, String, String, f64)> = {
        let mut seen = seen.lock();
        items
            .into_iter()
            .filter_map(|item| {
                let hash = item
                    .get("infohash")
                    .filter(|v| truthy(v))
                    .map(|v| js_string(Some(v)).to_lowercase())?;

                if !crate::re!(r"^[0-9a-f]{40}$").is_match(&hash) {
                    return None;
                }
                let title = item.get("title")?.as_str()?.trim().to_owned();
                let size = number_or_zero(item.get("size"));
                if title.trim().is_empty() || !size.is_finite() || size <= 0.0 {
                    return None;
                }
                usable += 1;
                if !seen.insert(hash.clone()) {
                    return None;
                }
                Some((item, hash, title, size))
            })
            .collect()
    };
    if supplied > 0 && usable == 0 {
        return Err(CrawlError::new("Invalid BitSearch API result format"));
    }
    if supplied > usable {
        crate::engine::search::library::write::note_partial(
            "BitSearch skipped unrecognized release rows.",
        );
    }
    let mut rows = Vec::new();
    for (item, hash, title, size) in fresh {
        let seeders = item.get("seeders").cloned().unwrap_or(Value::Null);
        let leechers = item.get("leechers").cloned().unwrap_or(Value::Null);
        let mut row = row_of(json!({
            "title": title,
            "info_hash": hash,
            "magnet_link": format!("magnet:?xt=urn:btih:{hash}&dn={}&tr=udp://tracker.opentrackr.org:1337/announce&tr=udp://tracker.coppersurfer.tk:6969/announce&tr=udp://tracker.openbittorrent.com:80/announce&tr=open.demonii.com:1337/announce", encode_uri_component(&title)),
            "size_bytes": item.get("size").cloned().unwrap_or(json!(0)),
            "size_text": format_bytes(size),
            "seeders": int_or_zero(Some(&seeders)),
            "leechers": int_or_zero(Some(&leechers)),
            "category": guess_category(&title),
            "source": SOURCE,
            "published_date": item.get("createdAt").filter(|v| truthy(v)).cloned(),
        }));
        attach_activity(&mut row, SOURCE, seeders, leechers);
        rows.push(row);
    }
    log(&format!(
        "BitSearch API: Found {} unique matches ({how}). Saving...",
        rows.len()
    ));
    save_torrents(engine, rows).await.map_err(CrawlError::new)
}

#[cfg(test)]
mod response_tests {
    use super::*;

    #[test]
    fn only_a_successful_empty_list_means_no_matches() {
        assert!(api_items(json!({"results":[]})).unwrap().is_empty());
        assert!(api_items(json!({"results":[{"title":"example"}]})).is_ok());
        for data in [
            json!({"success":false,"results":[]}),
            json!({"error":"unavailable","results":[]}),
            json!({"results":null}),
            json!({"message":"try later"}),
        ] {
            assert!(api_items(data).is_err());
        }
    }

    #[test]
    fn both_unavailable_backoff_skips_website_fallback_until_expiry() {
        let mut state = State::default();
        let now = 1_700_000_000_000;
        let msg = state.remember_both_unavailable(
            BOTH_UNAVAILABLE_BACKOFF_MS,
            "neither its API nor its website answered in time",
            now,
        );
        assert!(msg.starts_with("BitSearch unavailable:"));
        let blocked = state.available("", now + 1_000).unwrap_err();
        assert!(blocked.code_is(BOTH_UNAVAILABLE_CODE));
        assert!(!website::eligible(&blocked));
        assert!(state
            .available("", now + BOTH_UNAVAILABLE_BACKOFF_MS + 1)
            .is_ok());
        state.remember_both_unavailable(
            BOTH_UNAVAILABLE_BACKOFF_MS,
            "neither its API nor its website answered in time",
            now,
        );
        state.clear_outage_backoff();
        assert!(state.available("", now + 1_000).is_ok());
    }
}
