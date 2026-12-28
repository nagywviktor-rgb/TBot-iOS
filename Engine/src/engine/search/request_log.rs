use super::task::CrawlError;
use super::util::iso_now;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::time::Instant;

const FILE: &str = "source-requests.jsonl";
const MAX_BYTES: u64 = 4 * 1024 * 1024;

static WRITER: Lazy<Mutex<Sender<(PathBuf, String)>>> = Lazy::new(|| {
    let (send, receive) = channel::<(PathBuf, String)>();
    std::thread::Builder::new()
        .name("source-request-log".into())
        .spawn(move || {
            for (dir, line) in receive {
                append(&dir, &line);
            }
        })
        .expect("start the source request log writer");
    Mutex::new(send)
});

fn append(dir: &Path, line: &str) {
    use std::io::Write;
    let path = dir.join(FILE);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() >= MAX_BYTES) {
        let _ = std::fs::rename(&path, dir.join("source-requests.1.jsonl"));
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = file.write_all(line.as_bytes());
    }
}

fn write(dir: &Path, record: Value) {
    let line = format!("{record}\n");
    let _ = WRITER.lock().send((dir.to_path_buf(), line));
}

fn live() -> bool {
    super::library::write::current_context().is_some()
}

pub struct Request {
    dir: PathBuf,
    source: String,
    host: String,
    method: String,
    backup: bool,
    live: bool,
    at: String,
    started: Instant,
    done: bool,
}

impl Request {
    pub fn start(dir: &Path, source: &str, url: &url::Url, method: &str, backup: bool) -> Self {
        Request {
            dir: dir.to_path_buf(),
            source: source.to_string(),
            host: url.host_str().unwrap_or("").to_string(),
            method: method.to_string(),
            backup,
            live: live(),
            at: iso_now(),
            started: Instant::now(),
            done: false,
        }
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
        write(
            &self.dir,
            json!({
                "at": self.at, "kind": "request", "source": self.source, "host": self.host, "method": self.method,
                "outcome": outcome, "status": status, "ms": self.started.elapsed().as_millis() as u64, "bytes": bytes,
                "backup": self.backup, "live": self.live,
            }),
        );
    }
}

impl Drop for Request {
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

#[inline(always)]
pub fn profile(_line: impl FnOnce() -> String) {}

pub fn saved(dir: &Path, source: &str, rows: usize) {
    write(
        dir,
        json!({ "at": iso_now(), "kind": "save", "source": source, "rows": rows, "live": true }),
    );
}
