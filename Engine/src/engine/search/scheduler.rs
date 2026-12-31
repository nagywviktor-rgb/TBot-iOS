use super::task::{delay, run_crawl_task, CrawlError, CrawlResult, Signal};
use super::util::{iso, now_ms};
use futures::future::BoxFuture;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use tokio::sync::oneshot;

#[derive(Clone, Copy, Debug)]
pub struct Profile {
    pub concurrency: usize,
    pub min_delay_ms: i64,
    pub retries: u32,
    pub retry_base_delay_ms: i64,
    pub retry_max_delay_ms: i64,
}

const DEFAULT: Profile = Profile {
    concurrency: 3,
    min_delay_ms: 0,
    retries: 0,
    retry_base_delay_ms: 800,
    retry_max_delay_ms: 5000,
};

fn profile(source: &str) -> Profile {
    let p = |concurrency, min_delay_ms, retries, retry_base_delay_ms| Profile {
        concurrency,
        min_delay_ms,
        retries,
        retry_base_delay_ms,
        retry_max_delay_ms: 5000.max(retry_base_delay_ms),
    };
    if super::sources::additional::ADDITIONAL_SOURCES.contains(&source) {
        return p(1, 0, 0, 800);
    }
    match source {
        "SolidTorrents" => p(1, 1500, 0, 800),
        "AList" => p(3, 100, 1, 600),
        "Knaben" => p(4, 80, 1, 500),
        "Mini4k" => p(2, 150, 1, 700),
        "BitSearch" => p(2, 350, 1, 1000),
        "BitSearch API" => p(1, 1500, 0, 1000),
        "BT4G" => p(1, 1000, 0, 1000),
        // LimeTorrents retries each listing page locally, including page one.
        "LimeTorrents" => p(2, 80, 0, 500),

        "Torrent Claw (VIP)" => p(4, 100, 1, 500),
        "SeedHub" => p(2, 400, 1, 1000),
        _ => DEFAULT,
    }
}

fn normalize(source: &str) -> String {
    let s = source.trim();
    if s.is_empty() {
        "Unknown".into()
    } else {
        s.to_string()
    }
}

pub fn is_tls_handshake_error(err: &CrawlError) -> bool {
    crate::re!(r"(?i)tls|ssl|eproto|cert_|unable to verify the first certificate|disconnected before secure|secure tls connection").is_match(&err.message)
        || crate::re!(r"(?i)ERR_SSL|ERR_TLS|EPROTO|UNABLE_TO_VERIFY_LEAF_SIGNATURE|CERT_HAS_EXPIRED").is_match(err.code.as_deref().unwrap_or(""))
}

pub fn is_rate_limit_error(err: &CrawlError) -> bool {
    let data = err.data_object();
    let field = ["error", "title", "message"]
        .iter()
        .find_map(|k| {
            data.get(*k)
                .filter(|v| super::util::truthy(v))
                .map(|v| super::util::js_string(Some(v)))
        })
        .unwrap_or_default();
    err.rate_limited
        || err.status == Some(429)
        || crate::re!(r"(?i)rate.?limit|free tier limit|too many requests|retry after|(?-u:\b)(?:http|status(?: code)?)\s+429(?-u:\b)").is_match(&err.message)
        || crate::re!(r"(?i)rate.?limit|free tier limit|too many requests").is_match(&field)
}

pub fn is_timeout_error(err: &CrawlError) -> bool {
    crate::re!(r"(?i)ETIMEDOUT|ESOCKETTIMEDOUT|ECONNABORTED")
        .is_match(err.code.as_deref().unwrap_or(""))
        || crate::re!(r"(?i)timeout of [0-9]+ms exceeded|timed\s+out").is_match(&err.message)
}

fn answers_silence_itself(source: &str) -> bool {
    crate::re!(r"(?i)^bitsearch").is_match(source)
}

pub fn is_retryable_error(err: &CrawlError) -> bool {
    if err.code_is("TBOT_CRAWL_DEADLINE") || crate::re!(r"(?i)hard-timeout").is_match(&err.message)
    {
        return false;
    }
    if is_rate_limit_error(err)
        || is_tls_handshake_error(err)
        || err.code_is("TBOT_CANCELLED")
        || err.code_is("TBOT_STORAGE")
        || matches!(err.status, Some(400..=407 | 409..=499))
    {
        return false;
    }
    if is_timeout_error(err) || matches!(err.status, Some(408 | 500..=599)) {
        return true;
    }
    crate::re!(r"(?i)ECONNRESET|ETIMEDOUT|ESOCKETTIMEDOUT|ECONNABORTED|ENOTFOUND|EAI_AGAIN")
        .is_match(err.code.as_deref().unwrap_or(""))
        || crate::re!(r"(?i)timeout|socket hang up|network error").is_match(&err.message)
}

const MAX_LOCAL_COOLDOWN_MS: i64 = 10 * 60 * 1000;
fn parse_retry_until(err: &CrawlError) -> i64 {
    server_retry_until(err).min(now_ms() + MAX_LOCAL_COOLDOWN_MS)
}

fn server_retry_until(err: &CrawlError) -> i64 {
    let now = now_ms();
    let data = err.data_object();
    let reset = data
        .get("limit")
        .and_then(|l| l.get("resetAt"))
        .filter(|v| super::util::truthy(v))
        .and_then(|v| super::util::parse_date(&super::util::js_string(Some(v))));
    if let Some(reset) = reset.filter(|r| *r > now) {
        return reset;
    }
    let retry_after = {
        let v = data
            .get("retry_after")
            .filter(|v| super::util::truthy(v))
            .cloned()
            .or_else(|| err.retry_after.clone().map(Value::String));
        let n = super::util::number(v.as_ref());
        if n.is_finite() {
            n
        } else {
            0.0
        }
    };

    let retry_timestamp = |delay_ms: i64| {
        now.checked_add(delay_ms).filter(|until| {
            chrono::DateTime::<chrono::Utc>::from_timestamp_millis(*until).is_some()
        })
    };
    if retry_after > 0.0 {
        let delay_ms = retry_after * 1000.0;
        if delay_ms.is_finite() && delay_ms < i64::MAX as f64 {
            if let Some(until) = retry_timestamp(delay_ms as i64) {
                return until;
            }
        }
    }

    if let Some(until) = err
        .retry_after
        .as_deref()
        .and_then(|header| httpdate::parse_http_date(header).ok())
        .and_then(|date| date.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .filter(|until| *until > now)
    {
        return until;
    }
    if let Some(c) = crate::re!(r"(?i)retry after\s+([0-9T:.\-+Z]+)").captures(&err.message) {
        if let Some(parsed) = super::util::parse_date(&c[1]).filter(|p| *p > now) {
            return parsed;
        }
    }
    if let Some(c) = crate::re!(r"(?i)cooldown\s+([0-9]+)\s*m").captures(&err.message) {
        if let Some(until) = c[1]
            .parse::<i64>()
            .ok()
            .and_then(|minutes| minutes.checked_mul(60_000))
            .and_then(retry_timestamp)
        {
            return until;
        }
    }

    now + 20 * 1000
}

pub type SnapshotHook = Arc<dyn Fn(Value) + Send + Sync>;
pub type RetryHook = Arc<dyn Fn(u32, i64, String) + Send + Sync>;
pub type CooldownHook = Arc<dyn Fn(Value, &CrawlError) + Send + Sync>;

#[derive(Clone, Default)]
pub struct Hooks {
    pub signal: Option<Signal>,
    pub timeout_ms: u64,
    pub on_queue: Option<SnapshotHook>,
    pub on_start: Option<SnapshotHook>,
    pub on_retry: Option<RetryHook>,
    pub on_cooldown: Option<CooldownHook>,
    pub on_finish: Option<SnapshotHook>,
}

enum Grant {
    Start(ActiveSlot),
    Cooldown(CrawlError),
}

struct Waiter {
    id: u64,
    reply: oneshot::Sender<Grant>,
    hooks: Hooks,
}

#[derive(Default)]
struct SourceState {
    active: usize,
    queue: VecDeque<Waiter>,
    next_available: i64,
    cooldown_until: i64,
    retry_not_before: i64,
    cooldown_reason: String,
    cooldown_account_quota: bool,
    timer: bool,
}

impl SourceState {
    fn blocked_until(&self) -> i64 {
        self.cooldown_until.max(self.retry_not_before)
    }
}

struct Queued<'a>(&'a Scheduler, &'a str, u64);
impl Drop for Queued<'_> {
    fn drop(&mut self) {
        if let Some(state) = self.0.states.lock().get_mut(self.1) {
            state.queue.retain(|w| w.id != self.2);
        }
    }
}

struct ActiveSlot {
    scheduler: Arc<Scheduler>,
    source: String,
    released: bool,
}

impl ActiveSlot {
    fn new(scheduler: Arc<Scheduler>, source: &str) -> Self {
        ActiveSlot {
            scheduler,
            source: source.to_string(),
            released: false,
        }
    }

    fn release(&mut self) {
        if std::mem::replace(&mut self.released, true) {
            return;
        }
        let min_delay = profile(&self.source).min_delay_ms;
        let mut states = self.scheduler.states.lock();
        let state = states.entry(self.source.clone()).or_default();
        state.active = state.active.saturating_sub(1);
        state.next_available = if min_delay > 0 {
            now_ms() + min_delay
        } else {
            0
        };
    }
}

impl Drop for ActiveSlot {
    fn drop(&mut self) {
        if !self.released {
            self.release();
            self.scheduler.drain(&self.source);
        }
    }
}

#[derive(Default)]
pub struct Scheduler {
    states: Mutex<HashMap<String, SourceState>>,
    next_id: std::sync::atomic::AtomicU64,
}

pub static SCHEDULER: Lazy<Arc<Scheduler>> = Lazy::new(|| Arc::new(Scheduler::default()));

type AttemptFn = Arc<dyn Fn(Signal) -> BoxFuture<'static, CrawlResult<usize>> + Send + Sync>;

impl Scheduler {
    pub fn snapshot(&self, source: &str) -> Value {
        let source = normalize(source);
        let profile = profile(&source);
        let states = self.states.lock();
        let (active, queued, cooldown_until, reason) = states
            .get(&source)
            .map(|s| {
                (
                    s.active,
                    s.queue.len(),
                    s.blocked_until(),
                    s.cooldown_reason.clone(),
                )
            })
            .unwrap_or((0, 0, 0, String::new()));
        json!({
            "source": source,
            "active": active,
            "queued": queued,
            "concurrency": profile.concurrency,
            "minDelayMs": profile.min_delay_ms,
            "cooldownUntil": if cooldown_until > now_ms() { json!(iso(cooldown_until)) } else { Value::Null },
            "cooldownReason": if reason.is_empty() { Value::Null } else { json!(reason) },
        })
    }

    pub async fn run(
        self: &Arc<Self>,
        source: &str,
        task: AttemptFn,
        hooks: Hooks,
    ) -> CrawlResult<usize> {
        let source = normalize(source);
        if let Some(signal) = &hooks.signal {
            signal.throw_if_aborted()?;
        }
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (reply, receive) = oneshot::channel();
        self.states
            .lock()
            .entry(source.clone())
            .or_default()
            .queue
            .push_back(Waiter {
                id,
                reply,
                hooks: hooks.clone(),
            });
        if let Some(hook) = &hooks.on_queue {
            hook(self.snapshot(&source));
        }
        self.drain(&source);
        let queued = Queued(self, &source, id);
        let mut receive = receive;
        let grant = match &hooks.signal {
            Some(signal) => {
                tokio::select! {
                    biased;
                    _ = signal.cancelled() => {

                        return Err(signal.reason());
                    }
                    grant = &mut receive => grant,
                }
            }
            None => receive.await,
        };
        drop(queued);
        match grant {
            Err(_) => Err(match &hooks.signal {
                Some(signal) if signal.aborted() => signal.reason(),
                _ => CrawlError::new("Crawler scheduler stopped"),
            }),
            Ok(Grant::Cooldown(err)) => Err(err),
            Ok(Grant::Start(mut slot)) => {
                if let Some(hook) = &hooks.on_start {
                    hook(self.snapshot(&source));
                }
                let profile = profile(&source);
                let result = self
                    .clone()
                    .run_with_retries(&source, task, &hooks, profile)
                    .await;
                slot.release();
                if let Some(hook) = &hooks.on_finish {
                    hook(self.snapshot(&source));
                }
                self.drain(&source);
                result
            }
        }
    }

    fn drain(self: &Arc<Self>, source: &str) {
        let profile = profile(source);
        let mut cooldown_notices: Vec<(Hooks, CrawlError)> = Vec::new();
        {
            let mut states = self.states.lock();
            let state = states.entry(source.to_string()).or_default();
            while state.active < profile.concurrency && !state.queue.is_empty() {
                let now = now_ms();

                let adapter_cooldown = state.cooldown_account_quota;
                if state.blocked_until() > now && !adapter_cooldown {
                    let Some(waiter) = state.queue.pop_front() else {
                        break;
                    };
                    let reason = if state.cooldown_reason.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", state.cooldown_reason)
                    };
                    let err = CrawlError::new(format!(
                        "{source} is cooling down until {}{reason}",
                        iso(state.blocked_until())
                    ))
                    .rate_limited();
                    cooldown_notices.push((waiter.hooks.clone(), err.clone()));
                    let _ = waiter.reply.send(Grant::Cooldown(err));
                    continue;
                }
                let wait = (state.next_available - now).max(0);
                if wait > 0 {
                    if !state.timer {
                        state.timer = true;
                        let this = self.clone();
                        let source = source.to_string();
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(wait as u64)).await;
                            if let Some(state) = this.states.lock().get_mut(&source) {
                                state.timer = false;
                            }
                            this.drain(&source);
                        });
                    }
                    break;
                }
                let Some(waiter) = state.queue.pop_front() else {
                    break;
                };
                if waiter.hooks.signal.as_ref().is_some_and(Signal::aborted) {
                    continue;
                }
                if adapter_cooldown {
                    state.cooldown_until = 0;
                    state.retry_not_before = 0;
                    state.cooldown_reason.clear();
                    state.cooldown_account_quota = false;
                }
                state.active += 1;
                let slot = ActiveSlot::new(self.clone(), source);
                if let Err(Grant::Start(mut slot)) = waiter.reply.send(Grant::Start(slot)) {
                    slot.released = true;
                    state.active -= 1;
                }
            }
        }
        for (hooks, err) in cooldown_notices {
            if let Some(hook) = &hooks.on_cooldown {
                hook(self.snapshot(source), &err);
            }
        }
    }

    async fn run_with_retries(
        self: Arc<Self>,
        source: &str,
        task: AttemptFn,
        hooks: &Hooks,
        profile: Profile,
    ) -> CrawlResult<usize> {
        let this = self.clone();
        let source_owned = source.to_string();
        let hooks_inner = hooks.clone();
        run_crawl_task(
            source,
            hooks.timeout_ms,
            hooks.signal.clone(),
            move |signal| async move {
                let mut attempt = 0u32;
                loop {
                    signal.throw_if_aborted()?;
                    match task(signal.clone()).await {
                        Ok(count) => return Ok(count),
                        Err(err) => {
                            if signal.aborted() {
                                return Err(signal.reason());
                            }
                            if is_rate_limit_error(&err) {
                                {
                                    let mut states = this.states.lock();
                                    let state = states.entry(source_owned.clone()).or_default();
                                    state.cooldown_until =
                                        state.cooldown_until.max(parse_retry_until(&err));
                                    // Never occupy a worker to sleep through a remote quota.
                                    // Keep the server's embargo even after our local delay expires.
                                    state.retry_not_before =
                                        state.retry_not_before.max(server_retry_until(&err));
                                    state.cooldown_reason = if err.message.is_empty() {
                                        "rate limited".into()
                                    } else {
                                        err.message.clone()
                                    };
                                    state.cooldown_account_quota = source_owned
                                        == super::sources::bitsearch::SOURCE
                                        && err
                                            .code_is(super::sources::bitsearch::ACCOUNT_QUOTA_CODE);
                                }
                                if let Some(hook) = &hooks_inner.on_cooldown {
                                    hook(this.snapshot(&source_owned), &err);
                                }
                                return Err(err);
                            }
                            if answers_silence_itself(&source_owned) && is_timeout_error(&err) {
                                return Err(err);
                            }
                            if attempt >= profile.retries || !is_retryable_error(&err) {
                                return Err(err);
                            }
                            attempt += 1;
                            let backoff = profile
                                .retry_max_delay_ms
                                .min(profile.retry_base_delay_ms * 2i64.pow(attempt - 1));
                            if let Some(hook) = &hooks_inner.on_retry {
                                hook(attempt, backoff, err.message.clone());
                            }
                            delay(backoff as u64).await?;
                        }
                    }
                }
            },
        )
        .await
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;
    #[test]
    fn long_server_limit_does_not_occupy_local_queue() {
        let err = CrawlError {
            retry_after: Some("86400".into()),
            status: Some(429),
            ..Default::default()
        };
        assert!(parse_retry_until(&err) <= now_ms() + MAX_LOCAL_COOLDOWN_MS);
        assert!(server_retry_until(&err) > now_ms() + 86_000_000);
        assert!(!is_retryable_error(&err));
        assert!(is_retryable_error(&CrawlError::new("request timed out")));
        assert!(!is_retryable_error(
            &CrawlError::new("request timed out").status(403)
        ));
        assert!(!is_retryable_error(
            &CrawlError::new("timed out").code("TBOT_CRAWL_DEADLINE")
        ));
    }
}
