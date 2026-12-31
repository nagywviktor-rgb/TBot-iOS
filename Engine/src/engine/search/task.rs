use parking_lot::Mutex;
use serde_json::Value;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Default)]
pub struct CrawlError {
    pub message: String,
    pub code: Option<String>,
    pub status: Option<u16>,
    pub rate_limited: bool,
    pub data: Option<Box<Value>>,
    pub retry_after: Option<String>,
    pub has_response: bool,
}

impl CrawlError {
    pub fn new(message: impl Into<String>) -> Self {
        CrawlError {
            message: message.into(),
            ..Default::default()
        }
    }
    pub fn code(mut self, code: &str) -> Self {
        self.code = Some(code.to_string());
        self
    }
    pub fn status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }
    pub fn rate_limited(mut self) -> Self {
        self.rate_limited = true;
        self
    }
    pub fn code_is(&self, code: &str) -> bool {
        self.code.as_deref() == Some(code)
    }
    pub fn status_or_zero(&self) -> u16 {
        self.status.unwrap_or(0)
    }
    pub fn data_object(&self) -> serde_json::Map<String, Value> {
        self.data
            .as_deref()
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    }
    pub fn cancelled() -> Self {
        CrawlError::new("Search cancelled").code("TBOT_CANCELLED")
    }
}

impl std::fmt::Display for CrawlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CrawlError {}

impl From<String> for CrawlError {
    fn from(message: String) -> Self {
        CrawlError::new(message)
    }
}

impl From<&str> for CrawlError {
    fn from(message: &str) -> Self {
        CrawlError::new(message)
    }
}

pub type CrawlResult<T> = Result<T, CrawlError>;

// Verification is user time. Charge it to a separate, bounded allowance on the
// affected page, source and request, without pausing unrelated sources.
const VERIFY_ALLOWANCE: Duration = Duration::from_secs(90);
#[derive(Clone, Copy)]
struct Clock {
    since: tokio::time::Instant,
    excluded: Duration,
    paused_at: Option<tokio::time::Instant>,
    pauses: u32,
}
impl Default for Clock {
    fn default() -> Self {
        Self {
            since: tokio::time::Instant::now(),
            excluded: Duration::ZERO,
            paused_at: None,
            pauses: 0,
        }
    }
}
impl Clock {
    fn excluded(&self) -> Duration {
        (self.excluded + self.paused_at.map(|at| at.elapsed()).unwrap_or_default())
            .min(VERIFY_ALLOWANCE)
    }
    fn elapsed(&self) -> Duration {
        self.since.elapsed().saturating_sub(self.excluded())
    }
}
pub struct VerificationPause(Vec<Signal>);
impl Drop for VerificationPause {
    fn drop(&mut self) {
        for s in &self.0 {
            s.clock.send_modify(|c| {
                c.pauses = c.pauses.saturating_sub(1);
                if c.pauses == 0 {
                    c.excluded = c.excluded();
                    c.paused_at = None;
                }
            });
        }
    }
}

#[derive(Clone)]
pub struct Signal {
    clock: tokio::sync::watch::Sender<Clock>,
    token: CancellationToken,
    reason: Arc<Mutex<Option<CrawlError>>>,
    parent: Option<Arc<Signal>>,
}

impl Default for Signal {
    fn default() -> Self {
        Self::new()
    }
}

impl Signal {
    pub fn new() -> Self {
        Signal {
            clock: tokio::sync::watch::channel(Clock::default()).0,
            token: CancellationToken::new(),
            reason: Arc::new(Mutex::new(None)),
            parent: None,
        }
    }

    pub fn child(&self) -> Signal {
        Signal {
            clock: tokio::sync::watch::channel(Clock::default()).0,
            token: self.token.child_token(),
            reason: Arc::new(Mutex::new(None)),
            parent: Some(Arc::new(self.clone())),
        }
    }

    pub(crate) fn verification_elapsed(&self) -> Duration {
        self.clock.borrow().excluded()
    }
    pub fn pause_verification(&self) -> VerificationPause {
        let mut chain = Vec::new();
        let mut current = Some(self);
        while let Some(s) = current {
            s.clock.send_modify(|c| {
                if c.pauses == 0 {
                    c.paused_at = Some(tokio::time::Instant::now());
                }
                c.pauses += 1;
            });
            chain.push(s.clone());
            current = s.parent.as_deref();
        }
        VerificationPause(chain)
    }

    pub async fn wait_budget(&self, budget: Duration) {
        let mut clock = self.clock.subscribe();
        let until = clock.borrow_and_update().elapsed() + budget;
        loop {
            let current = *clock.borrow_and_update();
            let left = until.saturating_sub(current.elapsed());
            if left.is_zero() {
                return;
            }
            let pause = if current.paused_at.is_some() {
                VERIFY_ALLOWANCE.saturating_sub(current.excluded())
            } else {
                Duration::ZERO
            };
            tokio::select! {
                _=tokio::time::sleep(left+pause)=>{},
                _=clock.changed()=>{},
            }
        }
    }

    pub fn abort(&self, reason: CrawlError) {
        {
            let mut own = self.reason.lock();
            if own.is_none() && !self.token.is_cancelled() {
                *own = Some(reason);
            }
        }
        self.token.cancel();
    }

    pub fn aborted(&self) -> bool {
        self.token.is_cancelled()
    }

    pub fn reason(&self) -> CrawlError {
        if let Some(reason) = self.reason.lock().clone() {
            return reason;
        }
        match &self.parent {
            Some(parent) if parent.aborted() => parent.reason(),
            _ => CrawlError::new("This operation was aborted").code("ABORT_ERR"),
        }
    }

    pub fn throw_if_aborted(&self) -> CrawlResult<()> {
        if self.aborted() {
            Err(self.reason())
        } else {
            Ok(())
        }
    }

    pub async fn cancelled(&self) {
        self.token.cancelled().await
    }

    pub async fn race<T>(&self, work: impl Future<Output = CrawlResult<T>>) -> CrawlResult<T> {
        self.throw_if_aborted()?;
        tokio::select! {
            biased;
            _ = self.token.cancelled() => Err(self.reason()),
            result = work => result,
        }
    }
}

tokio::task_local! {
    static CURRENT: Signal;
    static FETCH_PROGRESS: tokio::sync::watch::Sender<tokio::time::Instant>;
}

pub fn note_fetch_progress() {
    let _ = FETCH_PROGRESS.try_with(|progress| progress.send_replace(tokio::time::Instant::now()));
}

pub async fn with_fetch_progress_timeout<T>(
    source: &str,
    timeout_ms: u64,
    signal: &Signal,
    work: impl Future<Output = CrawlResult<T>>,
) -> CrawlResult<T> {
    let (progress, mut updates) = tokio::sync::watch::channel(tokio::time::Instant::now());
    FETCH_PROGRESS.scope(progress, async {
        tokio::pin!(work);
        loop {
            let _ = updates.borrow_and_update();
            tokio::select! {
                biased;
                _ = signal.cancelled() => return Err(signal.reason()),
                result = &mut work => return result,
                _ = updates.changed() => {},
                _ = signal.wait_budget(Duration::from_millis(timeout_ms)) => {
                    let error = CrawlError::new(format!("{source} hard-timeout after {}s without fetch progress", timeout_ms as f64 / 1000.0)).code("TBOT_CRAWL_DEADLINE");
                    signal.abort(error.clone());
                    return Err(error);
                }
            }
        }
    }).await
}

pub fn current_signal() -> Option<Signal> {
    CURRENT.try_with(|s| s.clone()).ok()
}

pub fn throw_if_cancelled() -> CrawlResult<()> {
    match current_signal() {
        Some(signal) => signal.throw_if_aborted(),
        None => Ok(()),
    }
}

pub async fn with_signal<T>(signal: Signal, work: impl Future<Output = T>) -> T {
    CURRENT.scope(signal, work).await
}

pub async fn guarded<T>(
    extra: Option<&Signal>,
    work: impl Future<Output = CrawlResult<T>>,
) -> CrawlResult<T> {
    let current = current_signal();
    match (current, extra) {
        (Some(a), Some(b)) => {
            a.throw_if_aborted()?;
            b.throw_if_aborted()?;
            tokio::select! {
                biased;
                _ = a.cancelled() => Err(a.reason()),
                _ = b.cancelled() => Err(b.reason()),
                result = work => result,
            }
        }
        (Some(a), None) => a.race(work).await,
        (None, Some(b)) => b.race(work).await,
        (None, None) => work.await,
    }
}

pub async fn run_crawl_task<T, F, Fut>(
    source: &str,
    timeout_ms: u64,
    parent: Option<Signal>,
    work: F,
) -> CrawlResult<T>
where
    F: FnOnce(Signal) -> Fut,
    Fut: Future<Output = CrawlResult<T>>,
{
    let parent = parent.or_else(current_signal);
    let signal = match &parent {
        Some(p) => p.child(),
        None => Signal::new(),
    };
    signal.throw_if_aborted()?;
    let work = with_signal(signal.clone(), signal.race(work(signal.clone())));
    if timeout_ms == 0 {
        return work.await;
    }
    tokio::select! {
        biased;
        _=signal.wait_budget(Duration::from_millis(timeout_ms))=>{
            let err=CrawlError::new(format!("{source} hard-timeout after {}s",timeout_ms as f64/1000.)).code("TBOT_CRAWL_DEADLINE");
            signal.abort(err.clone());
            Err(err)
        }
        result=work=>result,
    }
}

pub async fn delay(ms: u64) -> CrawlResult<()> {
    guarded(None, async {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        Ok(())
    })
    .await
}
