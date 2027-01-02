use crate::engine::search::task::{
    current_signal, CrawlError, CrawlResult, Signal, VerificationPause,
};
use parking_lot::{Condvar, Mutex};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        LazyLock,
    },
    time::Duration,
};
use tokio::sync::oneshot;

type Reply = oneshot::Sender<CrawlResult<String>>;
// Serve the oldest waiting page first, even when several sources paginate.
struct Page {
    request: Option<String>,
    reply: Reply,
    started: Option<oneshot::Sender<()>>,
    signal: Signal,
    pause: Option<VerificationPause>,
}
static REVISION: AtomicU64 = AtomicU64::new(1);
static JOBS: LazyLock<Mutex<BTreeMap<u64, Page>>> = LazyLock::new(Default::default);
static JOB_READY: LazyLock<Condvar> = LazyLock::new(Condvar::new);
static NEXT: AtomicU64 = AtomicU64::new(1);
struct Job(u64);
impl Drop for Job {
    fn drop(&mut self) {
        let removed = JOBS.lock().remove(&self.0);
        if removed.is_some() {
            wake();
        }
    }
}

static SESSIONS: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
pub fn use_session(source: &str) {
    if matches!(source, "SeedHub" | "LimeTorrents" | "Torrentela" | "Mini4k") {
        SESSIONS.lock().insert(source.to_owned());
    }
}
pub fn uses_session(source: &str) -> bool {
    SESSIONS.lock().contains(source)
}
fn check_target(url: &str, kind: &str) -> Result<(), String> {
    let target = url::Url::parse(url).map_err(|_| "Invalid web address")?;
    let allowed = match target.host_str() {
        Some("sidhub.cc") => matches!(kind, "page" | "tabs" | "link"),
        Some("www.limetorrents.fun") => kind == "lime",
        Some("torrentela.com") => kind == "torrentela",
        Some("mini4k.io") => kind == "mini4k",
        _ => false,
    };
    if target.scheme() != "https"
        || !allowed
        || !target.username().is_empty()
        || target.password().is_some()
        || target.port().is_some()
    {
        return Err("Unsupported host".into());
    }
    Ok(())
}

const PAGE_TIMEOUT: &str = "Website page timed out.";
const CONNECTION_LOST: &str = "Website connection lost.";
const TORRENTELA_PAGE_MS: u64 = 23_000;
const RETRY_DELAY_MS: u64 = 600;
pub const TORRENTELA_IDLE_MS: u64 = 2 * TORRENTELA_PAGE_MS + RETRY_DELAY_MS + 3_000;

// A failed page should not restart successful title variants or earlier pages.
pub async fn torrentela_page(url: &str) -> CrawlResult<String> {
    let load = || render_page(url, TORRENTELA_PAGE_MS, "torrentela");
    let result = load().await;
    if let Err(reason) = &result {
        if url.starts_with("https://torrentela.com/all/torrents/")
            && !reason.rate_limited
            && reason.retry_after.is_none()
            && (matches!(reason.message.as_str(), PAGE_TIMEOUT | CONNECTION_LOST)
                || reason.code_is("TBOT_LAYOUT")
                || matches!(reason.status, Some(408 | 500 | 502 | 503 | 504)))
        {
            tokio::time::sleep(Duration::from_millis(RETRY_DELAY_MS)).await;
            return load().await;
        }
    }
    result
}

// Keep HTTP and transport errors intact for sources that retry individual pages.
pub async fn render_page(url: &str, ms: u64, kind: &str) -> CrawlResult<String> {
    check_target(url, kind)?;
    let job = Job(NEXT.fetch_add(1, Ordering::Relaxed));
    let (tx, rx) = oneshot::channel();
    let owner = current_signal();
    let signal = owner.as_ref().map(Signal::child).unwrap_or_default();
    signal.throw_if_aborted()?;
    let (started, dispatched) = oneshot::channel();
    JOBS.lock().insert(
        job.0,
        Page {
            request: Some(json!({"id":job.0,"url":url,"kind":kind,"budget":ms}).to_string()),
            reply: tx,
            started: Some(started),
            signal: signal.clone(),
            pause: None,
        },
    );
    wake();
    // Queue and rendering have independent budgets. Only the reader that
    // actually takes a job can start its page timer.
    tokio::select! {
        biased;
        _=signal.cancelled()=>return Err(signal.reason()),
        start=dispatched=>start.map_err(|_| CrawlError::cancelled())?,
        _=signal.wait_budget(Duration::from_secs(45))=>return Err(CrawlError::new("Website queue timed out.").code("TBOT_QUEUE_TIMEOUT")),
    }
    tokio::select! {
        biased;
        _=signal.cancelled()=>Err(signal.reason()),
        page=rx=>match page {
            Ok(Ok(s)) if !s.is_empty()=>Ok(s),
            Ok(Err(error))=>{
                // Stop sibling requests owned by this source attempt. The parent
                // search, other providers and foreground saves are independent.
                if error.code_is("TBOT_CANCELLED") {
                    if let Some(owner) = owner { owner.abort(error.clone()); }
                }
                Err(error)
            },
            _=>Err("Website did not return a page.".into()),
        },
        _=signal.wait_budget(Duration::from_millis(ms))=>Err(CrawlError::new(PAGE_TIMEOUT).code("ETIMEDOUT")),
    }
}

pub fn revision() -> u64 {
    REVISION.load(Ordering::Acquire)
}
pub fn wake() {
    let _jobs = JOBS.lock();
    REVISION.fetch_add(1, Ordering::Release);
    JOB_READY.notify_all();
}
pub fn wait(rev: u64, ms: u64) {
    let mut jobs = JOBS.lock();
    if revision() == rev {
        JOB_READY.wait_for(&mut jobs, Duration::from_millis(ms.clamp(1, 5000)));
    }
}
pub fn active(id: u64) -> bool {
    JOBS.lock().get(&id).is_some_and(|p| !p.signal.aborted())
}
pub fn verifying(id: u64, active: bool) {
    if let Some(page) = JOBS.lock().get_mut(&id) {
        if active && page.pause.is_none() && !page.signal.aborted() {
            page.pause = Some(page.signal.pause_verification());
        } else if !active {
            page.pause = None;
        }
    }
}
pub fn next() -> Option<String> {
    let mut jobs = JOBS.lock();
    for page in jobs.values_mut().filter(|p| !p.signal.aborted()) {
        if let Some(started) = page.started.take() {
            if started.send(()).is_ok() {
                return page.request.take();
            }
        }
    }
    None
}
pub fn finish(id: u64, s: String) {
    if let Some(page) = JOBS.lock().remove(&id) {
        let _ = page.reply.send(Ok(s));
    }
}

pub fn fail(id: u64, code: i32) {
    fail_with_retry(id, code, None)
}
pub fn fail_with_retry(id: u64, code: i32, retry_after: Option<String>) {
    if let Some(page) = JOBS.lock().remove(&id) {
        let mut reason: CrawlError = match code {
            400..=599 => {
                CrawlError::new(format!("Website returned HTTP {code}")).status(code as u16)
            }
            -999 => CrawlError::cancelled(),
            -20003 => {
                CrawlError::new("SeedHub did not provide a magnet link.").code("TBOT_MISSING_LINK")
            }
            -20002 => CrawlError::new("Website layout changed or did not finish loading.")
                .code("TBOT_LAYOUT"),
            -20001 => "Site verification required. Open the website.".into(),
            -1001 => CrawlError::new(PAGE_TIMEOUT).code("ETIMEDOUT"),
            -1005 => CrawlError::new(CONNECTION_LOST).code("ECONNRESET"),
            -1206..=-1200 => "Website secure connection failed.".into(),
            _ => "Website connection failed.".into(),
        };
        if matches!(code, 429 | 503) {
            reason.retry_after = retry_after.filter(|s| !s.is_empty() && s.len() <= 100);
        }
        if code == 429 || (code == 503 && reason.retry_after.is_some()) {
            reason.rate_limited = true;
        }
        let _ = page.reply.send(Err(reason));
    }
}

#[cfg(test)]
pub(crate) static BRIDGE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn torrentela_retries_only_transient_listing_failures_once() {
        let _lock = BRIDGE.lock().await;
        let listing = "https://torrentela.com/all/torrents/test.html?i=250";
        let detail = "https://torrentela.com/torrent/1/test.html";
        for (url, replies, expected) in [
            (listing, &[-1001, 200][..], "ok"),
            (listing, &[-1005, -1001][..], PAGE_TIMEOUT),
            (listing, &[-20001][..], "verification"),
            (listing, &[429][..], "429"),
            (listing, &[403][..], "403"),
            (listing, &[503, 200][..], "ok"),
            (listing, &[-20002, 200][..], "ok"),
            (listing, &[502, 504][..], "504"),
            (detail, &[-1001][..], PAGE_TIMEOUT),
        ] {
            let mut replies = replies.iter();
            let request = torrentela_page(url);
            tokio::pin!(request);
            let result = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    tokio::select! {
                        result = &mut request => break result,
                        _ = tokio::time::sleep(Duration::from_millis(5)) => {
                            if let Some(job) = next() {
                                let data: serde_json::Value = serde_json::from_str(&job).unwrap();
                                assert_eq!(data["url"], url);
                                let id = data["id"].as_u64().unwrap();
                                match *replies.next().expect("unexpected extra retry") {
                                    200 => finish(id, "ok".into()),
                                    code => fail(id, code),
                                }
                            }
                        }
                    }
                }
            })
            .await
            .unwrap();
            assert!(replies.next().is_none());
            if expected == "ok" {
                assert_eq!(result.unwrap(), expected);
            } else {
                assert!(result.unwrap_err().message.contains(expected));
            }
        }
    }

    #[tokio::test]
    async fn page_deadline_starts_on_dispatch_and_pauses_with_parent() {
        let _lock = BRIDGE.lock().await;
        let parent = Signal::new();
        let page = crate::engine::search::task::with_signal(
            parent.clone(),
            render_page("https://sidhub.cc/test", 100, "page"),
        );
        let drive = async {
            tokio::time::sleep(Duration::from_millis(140)).await;
            let data: serde_json::Value =
                serde_json::from_str(&next().expect("page expired while queued")).unwrap();
            let id = data["id"].as_u64().unwrap();
            verifying(id, true);
            assert!(tokio::time::timeout(
                Duration::from_millis(160),
                parent.wait_budget(Duration::from_millis(60))
            )
            .await
            .is_err());
            assert!(active(id));
            verifying(id, false);
            finish(id, "ready".into());
            assert!(!active(id));
        };
        let (page, _) = tokio::join!(page, drive);
        assert_eq!(page.unwrap(), "ready");
    }

    #[tokio::test]
    async fn dispatcher_timeout_retires_the_page_and_the_source() {
        use crate::engine::{fixture, search::live, Dispatcher};
        let _lock = BRIDGE.lock().await;
        let engine = fixture::engine().await;
        use_session("Torrentela");
        let dispatcher = Dispatcher::new(engine.clone());
        let search = dispatcher.dispatch(
            http::Method::GET,
            "/api/live-search?query=Sample&searchId=offline-bridge&sources=Torrentela",
            None,
            "application/json",
            Duration::from_millis(900),
        );
        let (result, id) = tokio::join!(search, async {
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Some(json) = next() {
                        let data: serde_json::Value = serde_json::from_str(&json).unwrap();
                        assert_eq!(data["url"], "https://torrentela.com/all/torrents/sample.html");
                        return data["id"].as_u64().unwrap();
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("no job reached the browser")
        });
        assert!(matches!(result,Err(e) if e.contains("timed out")));
        assert!(!active(id));
        finish(id, "obsolete page".into());
        assert!(next().is_none());
        let obj = live::get(&engine, "offline-bridge").unwrap();
        assert!(obj.abort.aborted() && obj.is_finished());
        assert_eq!(obj.state.lock().sources["Torrentela"]["activeTasks"], 0);
        assert!(engine
            .db
            .all("SELECT id FROM torrents", vec![])
            .await
            .unwrap()
            .is_empty());
        fixture::close(engine).await;
    }

    #[test]
    fn web_jobs_are_scoped_to_their_site() {
        assert!(check_target("https://www.limetorrents.fun/search/", "lime").is_ok());
        assert!(check_target("https://torrentela.com/", "torrentela").is_ok());
        assert!(check_target("https://mini4k.io/torrents/1", "mini4k").is_ok());
        assert!(check_target("https://mini4k.io/torrents/1", "link").is_err());
        assert!(check_target("https://torrentela.com/", "link").is_err());
        for kind in ["page", "tabs", "link"] {
            assert!(check_target("https://sidhub.cc/", kind).is_ok());
            assert!(check_target("https://www.seedhub.cc/", kind).is_err());
            assert!(check_target("https://sidhub.cc.example.org/", kind).is_err());
        }
        assert!(check_target("https://sidhub.cc/", "lime").is_err());
        for url in [
            "https://torrentela.com.example.org/",
            "http://torrentela.com/",
            "https://user@torrentela.com/",
            "https://torrentela.com:8080/",
        ] {
            assert!(check_target(url, "torrentela").is_err());
        }
    }

    #[tokio::test]
    async fn cancelled_or_missing_links_never_retry_or_start_cooldowns() {
        let _lock = BRIDGE.lock().await;
        for (code, kind) in [(-999, "TBOT_CANCELLED"), (-20003, "TBOT_MISSING_LINK")] {
            let parent = Signal::new();
            let owner = parent.child();
            let url = "https://sidhub.cc/link_start/1";
            let page = crate::engine::search::task::with_signal(
                owner.clone(),
                render_page(url, 1000, "link"),
            );
            let (result, id) = tokio::join!(page, async {
                tokio::task::yield_now().await;
                let job: serde_json::Value = serde_json::from_str(&next().unwrap()).unwrap();
                let id = job["id"].as_u64().unwrap();
                fail_with_retry(id, code, Some("120".into()));
                id
            });
            let err = result.unwrap_err();
            assert!(err.code_is(kind));
            assert!(err.retry_after.is_none() && !err.rate_limited);
            assert!(!crate::engine::search::scheduler::is_retryable_error(&err));
            assert!(!active(id));
            assert_eq!(owner.aborted(), code == -999);
            assert!(!parent.aborted());
        }
    }

    #[tokio::test]
    async fn lime_errors_keep_page_retry_information() {
        let _lock = BRIDGE.lock().await;
        let url = "https://www.limetorrents.fun/search/all/example/size/1/";
        for (code, retry) in [
            (503, true),
            (-1001, true),
            (-1005, true),
            (429, false),
            (403, false),
            (-20001, false),
        ] {
            let (result, _) = tokio::join!(render_page(url, 1000, "lime"), async {
                tokio::task::yield_now().await;
                let job: serde_json::Value = serde_json::from_str(&next().unwrap()).unwrap();
                fail(job["id"].as_u64().unwrap(), code);
            });
            let err = result.unwrap_err();
            assert_eq!(
                crate::engine::search::scheduler::is_retryable_error(&err),
                retry
            );
            if code > 0 {
                assert_eq!(err.status, Some(code as u16));
            }
        }
    }

    #[tokio::test]
    async fn browser_errors_reach_the_right_request() {
        let _lock = BRIDGE.lock().await;
        let (first, second, verification, _) = tokio::join!(
            render_page("https://sidhub.cc/a", 1000, "page"),
            render_page("https://sidhub.cc/b", 1000, "page"),
            render_page("https://sidhub.cc/c", 1000, "page"),
            async {
                tokio::task::yield_now().await;
                while let Some(job) = next() {
                    let job: serde_json::Value = serde_json::from_str(&job).unwrap();
                    let id = job["id"].as_u64().unwrap();
                    if job["url"] == "https://sidhub.cc/a" {
                        fail(id, 403);
                    } else if job["url"] == "https://sidhub.cc/c" {
                        fail(id, -20001);
                    } else {
                        finish(id, "ok".into());
                    }
                }
            }
        );
        assert!(first.unwrap_err().message.contains("403"));
        assert_eq!(second.unwrap(), "ok");
        assert!(verification.unwrap_err().message.contains("verification"));
    }
}
