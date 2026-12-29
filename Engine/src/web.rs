use parking_lot::{Condvar, Mutex};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        LazyLock,
    },
    time::Duration,
};
use tokio::sync::oneshot;

type Reply = oneshot::Sender<Result<String, String>>;
static JOBS: LazyLock<Mutex<HashMap<u64, (Option<String>, Reply)>>> =
    LazyLock::new(Default::default);
static JOB_READY: LazyLock<Condvar> = LazyLock::new(Condvar::new);
static NEXT: AtomicU64 = AtomicU64::new(1);
struct Job(u64);
impl Drop for Job {
    fn drop(&mut self) {
        JOBS.lock().remove(&self.0);
    }
}

static SESSIONS: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
pub fn use_session(source: &str) {
    if matches!(source, "SeedHub" | "LimeTorrents" | "Torrentela") {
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

pub async fn render(url: &str, ms: u64, kind: &str) -> Result<String, String> {
    check_target(url, kind)?;
    let job = Job(NEXT.fetch_add(1, Ordering::Relaxed));
    let (tx, rx) = oneshot::channel();
    JOBS.lock().insert(
        job.0,
        (
            Some(json!({"id":job.0,"url":url,"kind":kind}).to_string()),
            tx,
        ),
    );
    JOB_READY.notify_one();
    match tokio::time::timeout(Duration::from_millis(ms), rx).await {
        Ok(Ok(Ok(s))) if !s.is_empty() => Ok(s),
        Ok(Ok(Err(error))) => Err(error),
        Err(_) => Err("Website page timed out.".into()),
        _ => Err("Website did not return a page.".into()),
    }
}
pub fn next() -> Option<String> {
    JOBS.lock().values_mut().find_map(|v| v.0.take())
}
pub fn next_blocking() -> String {
    let mut jobs = JOBS.lock();
    loop {
        if let Some(job) = jobs.values_mut().find_map(|v| v.0.take()) {
            return job;
        }
        JOB_READY.wait(&mut jobs);
    }
}
pub fn finish(id: u64, s: String) {
    if let Some((_, tx)) = JOBS.lock().remove(&id) {
        let _ = tx.send(Ok(s));
    }
}

pub fn fail(id: u64, code: i32) {
    if let Some((_, tx)) = JOBS.lock().remove(&id) {
        let reason = match code {
            400..=599 => format!("Website returned HTTP {code}"),
            -20001 => "Site verification required. Open the website.".into(),
            -1001 => "Website page timed out.".into(),
            -1206..=-1200 => "Website secure connection failed.".into(),
            _ => "Website connection failed.".into(),
        };
        let _ = tx.send(Err(reason));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_jobs_are_scoped_to_their_site() {
        assert!(check_target("https://www.limetorrents.fun/search/", "lime").is_ok());
        assert!(check_target("https://torrentela.com/", "torrentela").is_ok());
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
    async fn browser_errors_reach_the_right_request() {
        let (first, second, verification, _) = tokio::join!(
            render("https://sidhub.cc/a", 1000, "page"),
            render("https://sidhub.cc/b", 1000, "page"),
            render("https://sidhub.cc/c", 1000, "page"),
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
        assert!(first.unwrap_err().contains("403"));
        assert_eq!(second.unwrap(), "ok");
        assert!(verification.unwrap_err().contains("verification"));
    }
}
