use parking_lot::Mutex;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        LazyLock,
    },
    time::Duration,
};
use tokio::sync::oneshot;

type Reply = oneshot::Sender<String>;
static JOBS: LazyLock<Mutex<HashMap<u64, (Option<String>, Reply)>>> =
    LazyLock::new(Default::default);
static NEXT: AtomicU64 = AtomicU64::new(1);
struct Job(u64);
impl Drop for Job {
    fn drop(&mut self) {
        JOBS.lock().remove(&self.0);
    }
}

pub async fn render(url: &str, ms: u64, kind: &str) -> Result<String, String> {
    let target = url::Url::parse(url).map_err(|_| "Invalid web address")?;
    if target.scheme() != "https"
        || !matches!(target.host_str(), Some("www.seedhub.cc" | "seedhub.cc"))
        || target.port().is_some()
    {
        return Err("Unsupported host".into());
    }
    let job = Job(NEXT.fetch_add(1, Ordering::Relaxed));
    let (tx, rx) = oneshot::channel();
    JOBS.lock().insert(
        job.0,
        (
            Some(json!({"id":job.0,"url":url,"kind":kind}).to_string()),
            tx,
        ),
    );
    match tokio::time::timeout(Duration::from_millis(ms), rx).await {
        Ok(Ok(s)) if !s.is_empty() => Ok(s),
        _ => Err("SeedHub did not return a page.".into()),
    }
}
pub fn next() -> Option<String> {
    JOBS.lock().values_mut().find_map(|v| v.0.take())
}
pub fn finish(id: u64, s: String) {
    if let Some((_, tx)) = JOBS.lock().remove(&id) {
        let _ = tx.send(s);
    }
}
