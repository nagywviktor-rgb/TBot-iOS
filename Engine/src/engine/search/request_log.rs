use super::task::CrawlError;
use super::util::iso_now;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc::{sync_channel, SyncSender},
    Arc, OnceLock,
};
use std::time::Instant;

const HISTORY: &str = "live-search-history.jsonl";
const REQUESTS: &str = "source-requests.jsonl";
const PREVIOUS: &str = "source-requests.1.jsonl";
const OPT_IN: &str = "diagnostics.enabled";
const MAX_HISTORY: u64 = 1024 * 1024;
const MAX_REQUESTS: u64 = 2 * 1024 * 1024;

struct Control {
    dir: PathBuf,
    // Odd generations record diagnostics. A clear invalidates queued records.
    generation: AtomicU64,
    files: Mutex<()>,
}
struct Entry {
    generation: u64,
    history: bool,
    line: String,
}

pub struct Diagnostics {
    control: Arc<Control>,
    writer: OnceLock<Option<SyncSender<Entry>>>,
    searches: AtomicU64,
    requests: AtomicU64,
}

impl Diagnostics {
    pub fn new(dir: PathBuf) -> Self {
        let enabled = std::fs::read_to_string(dir.join(OPT_IN)).is_ok_and(|s| s == "yes");
        Self {
            control: Arc::new(Control {
                dir,
                generation: AtomicU64::new(u64::from(enabled)),
                files: Mutex::new(()),
            }),
            writer: OnceLock::new(),
            searches: AtomicU64::new(0),
            requests: AtomicU64::new(0),
        }
    }
    fn generation(&self) -> Option<u64> {
        let generation = self.control.generation.load(Ordering::Acquire);
        (generation % 2 == 1).then_some(generation)
    }
    pub fn settings(&self, change: Option<&Value>) -> Result<Value, String> {
        let _guard = self.control.files.lock();
        let dir = &self.control.dir;
        if let Some(change) = change {
            if let Some(enabled) = change["enabled"].as_bool() {
                crate::paths::write_replacing_private(
                    &dir.join(OPT_IN),
                    if enabled { "yes" } else { "no" },
                )
                .map_err(|_| "Could not update search diagnostics.")?;
                if enabled != self.generation().is_some() {
                    self.control.generation.fetch_add(1, Ordering::AcqRel);
                }
            } else if change["clear"] == true {
                self.control.generation.fetch_add(2, Ordering::AcqRel);
                self.requests.store(0, Ordering::Relaxed);
                self.searches.store(0, Ordering::Relaxed);
                for name in [HISTORY, REQUESTS, PREVIOUS] {
                    match std::fs::remove_file(dir.join(name)) {
                        Ok(()) => (),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                        Err(_) => return Err("Could not clear all search diagnostics.".to_owned()),
                    }
                }
            } else {
                return Err("Invalid diagnostics setting.".to_owned());
            }
        }
        Ok(
            json!({"enabled":self.generation().is_some(),"searches":self.searches.load(Ordering::Relaxed),
            "requests":self.requests.load(Ordering::Relaxed)}),
        )
    }
    fn sender(&self) -> Option<&SyncSender<Entry>> {
        self.writer
            .get_or_init(|| {
                let control = self.control.clone();
                let (send, receive) = sync_channel::<Entry>(64);
                std::thread::Builder::new()
                    .name("search-diagnostics".into())
                    .spawn(move || {
                        for entry in receive {
                            let _guard = control.files.lock();
                            if control.generation.load(Ordering::Acquire) == entry.generation {
                                let _ = append(&control.dir, &entry);
                            }
                        }
                    })
                    .ok()?;
                Some(send)
            })
            .as_ref()
    }
    pub fn history(&self, record: impl FnOnce() -> Value) {
        self.searches.fetch_add(1, Ordering::Relaxed);
        self.write(true, record);
    }
    fn write(&self, history: bool, record: impl FnOnce() -> Value) {
        if let Some(generation) = self.generation() {
            if let Some(send) = self.sender() {
                let _ = send.try_send(Entry {
                    generation,
                    history,
                    line: format!("{}\n", record()),
                });
            }
        }
    }
}

fn append(dir: &Path, entry: &Entry) -> std::io::Result<()> {
    use std::io::Write;
    let path = dir.join(if entry.history { HISTORY } else { REQUESTS });
    let limit = if entry.history {
        MAX_HISTORY
    } else {
        MAX_REQUESTS
    };
    let len = entry.line.len() as u64;
    if len > limit {
        return Ok(());
    }
    let mut truncate = false;
    if std::fs::metadata(&path).is_ok_and(|m| m.len().saturating_add(len) > limit) {
        if entry.history {
            truncate = true;
        } else {
            std::fs::rename(&path, dir.join(PREVIOUS))?;
        }
    }
    std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(truncate)
        .append(!truncate)
        .open(&path)?
        .write_all(entry.line.as_bytes())
}

fn live() -> bool {
    super::library::write::current_context().is_some()
}

pub struct Request<'a> {
    log: &'a Diagnostics,
    generation: u64,
    source: String,
    host: String,
    method: String,
    backup: bool,
    live: bool,
    at: String,
    started: Instant,
    done: bool,
}

impl<'a> Request<'a> {
    pub fn start(
        log: &'a Diagnostics,
        source: &str,
        url: &url::Url,
        method: &str,
        backup: bool,
    ) -> Option<Self> {
        log.requests.fetch_add(1, Ordering::Relaxed);
        let generation = log.generation()?;
        Some(Request {
            log,
            generation,
            source: source.to_string(),
            host: url.host_str().unwrap_or("").to_string(),
            method: method.to_string(),
            backup,
            live: live(),
            at: iso_now(),
            started: Instant::now(),
            done: false,
        })
    }

    pub fn finish(mut self, answer: Result<(u16, usize), &CrawlError>) {
        self.done = true;
        let (outcome, status, bytes) = match answer {
            Ok((status, bytes)) => ("ok", Some(status), Some(bytes)),
            Err(error) => (outcome_of(error), error.status, None),
        };
        self.record(outcome, status, bytes);
    }

    fn record(&self, outcome: &str, status: Option<u16>, bytes: Option<usize>) {
        if self.log.generation() != Some(self.generation) {
            return;
        }
        if let Some(send) = self.log.sender() {
            let entry = json!({
                "at": self.at, "kind": "request", "source": self.source, "host": self.host, "method": self.method,
                "outcome": outcome, "status": status, "ms": self.started.elapsed().as_millis() as u64, "bytes": bytes,
                "backup": self.backup, "live": self.live,
            });
            let _ = send.try_send(Entry {
                generation: self.generation,
                history: false,
                line: format!("{entry}\n"),
            });
        }
    }
}
impl Drop for Request<'_> {
    fn drop(&mut self) {
        if !self.done {
            self.record("abandoned", None, None);
        }
    }
}

fn outcome_of(error: &CrawlError) -> &'static str {
    if error.status.is_some() {
        "http"
    } else if crate::re!(r"(?i)ETIMEDOUT|ESOCKETTIMEDOUT|ECONNABORTED")
        .is_match(error.code.as_deref().unwrap_or(""))
        || crate::re!(r"(?i)timed? ?out").is_match(&error.message)
    {
        "timeout"
    } else if error.message.to_lowercase().contains("cancel") {
        "cancelled"
    } else {
        "error"
    }
}

pub fn saved(log: &Diagnostics, source: &str, rows: usize) {
    log.write(
        false,
        || json!({ "at":iso_now(), "kind":"submit", "source":source, "rows":rows, "live":true }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn optional_history_is_bounded_and_clear_invalidates_queued_entries() {
        let dir = std::env::temp_dir().join(format!("tbot-logs-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).unwrap();
        let diag = Diagnostics::new(dir.clone());
        diag.history(|| panic!("built a private record without opt-in"));
        assert!(!dir.join(HISTORY).exists());
        diag.settings(Some(&json!({"enabled":true}))).unwrap();
        let generation = diag.generation().unwrap();
        for _ in 0..3 {
            append(
                &dir,
                &Entry {
                    generation,
                    history: true,
                    line: "a".repeat(MAX_HISTORY as usize / 2),
                },
            )
            .unwrap();
        }
        assert!(std::fs::metadata(dir.join(HISTORY)).unwrap().len() <= MAX_HISTORY);
        for _ in 0..100 {
            diag.history(|| json!({"query":"a"}));
        }
        diag.settings(Some(&json!({"clear":true}))).unwrap();
        assert_ne!(diag.generation().unwrap(), generation);
        diag.settings(Some(&json!({"enabled":false}))).unwrap();
        assert!(Diagnostics::new(dir.clone()).generation().is_none());
        assert!(!dir.join(HISTORY).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
