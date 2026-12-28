use super::{key_of, titles, Failure, Title};
use crate::engine::jsv::truthy;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::PathBuf;

use std::sync::Arc;

pub trait LikesStore: Send + Sync {
    fn list(&self) -> Result<Vec<Title>, Failure>;
    fn set(&self, kind: &str, id: i64, value: Option<Title>) -> Result<Vec<Title>, Failure>;
    fn keys(&self) -> Result<HashSet<String>, Failure> {
        Ok(self.list()?.iter().map(key_of).collect())
    }
}

pub struct FileStore {
    file: PathBuf,
    state: Mutex<Option<Arc<Vec<Title>>>>,
    write: Mutex<()>,
    #[cfg(any())]
    pub(super) fail_rename: std::sync::atomic::AtomicBool,
}

impl FileStore {
    pub fn new(file: PathBuf) -> Self {
        FileStore {
            file,
            state: Mutex::new(None),
            write: Mutex::new(()),
            #[cfg(any())]
            fail_rename: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn read(&self) -> Result<Arc<Vec<Title>>, Failure> {
        let mut state = self.state.lock();
        if let Some(likes) = &*state {
            return Ok(likes.clone());
        }
        let unreadable = || {
            Failure::new(
                500,
                "Your Discovery likes could not be read. The saved file has been preserved.",
            )
        };
        let likes = match std::fs::read_to_string(&self.file) {
            Ok(text) => {
                let parsed: Value = serde_json::from_str(&text).map_err(|_| unreadable())?;
                match (parsed.get("version"), parsed.get("likes")) {
                    (Some(v), Some(Value::Array(likes))) if v.as_f64() == Some(1.0) => likes
                        .iter()
                        .map(|item| item.as_object().cloned().unwrap_or_default())
                        .collect(),
                    _ => return Err(unreadable()),
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(_) => return Err(unreadable()),
        };
        let likes = Arc::new(likes);
        *state = Some(likes.clone());
        Ok(likes)
    }
}

fn sorted_likes(mut likes: Vec<Title>) -> Vec<Title> {
    likes.sort_by(|a, b| {
        let b_at = b.get("likedAt").and_then(Value::as_str).unwrap_or("");
        let a_at = a.get("likedAt").and_then(Value::as_str).unwrap_or("");
        b_at.cmp(a_at)
    });
    likes
}

impl LikesStore for FileStore {
    fn list(&self) -> Result<Vec<Title>, Failure> {
        Ok(sorted_likes(self.read()?.as_ref().clone()))
    }

    fn keys(&self) -> Result<HashSet<String>, Failure> {
        Ok(self.read()?.iter().map(key_of).collect())
    }

    fn set(&self, kind: &str, id: i64, value: Option<Title>) -> Result<Vec<Title>, Failure> {
        let _write = self.write.lock();
        let previous = self.read()?;
        let key = format!("{kind}:{id}");
        let mut likes: Vec<Title> = previous
            .iter()
            .filter(|item| key_of(item) != key)
            .cloned()
            .collect();
        if let Some(mut value) = value {
            let liked_at = previous
                .iter()
                .find(|item| key_of(item) == key)
                .and_then(|item| item.get("likedAt"))
                .filter(|v| truthy(Some(v)))
                .cloned()
                .unwrap_or_else(|| {
                    json!(chrono::Utc::now()
                        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                        .to_string())
                });
            value.insert("likedAt".into(), liked_at);
            likes.insert(0, value);
        }
        let next = json!({ "version": 1, "likes": titles(&likes) });
        let temp = PathBuf::from(format!(
            "{}.{}.tmp",
            self.file.display(),
            std::process::id()
        ));
        let write = (|| {
            if let Some(parent) = self.file.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(
                &temp,
                serde_json::to_string(&next).unwrap_or_default() + "\n",
            )?;
            #[cfg(any())]
            if self.fail_rename.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("fixture rename failure"));
            }
            std::fs::rename(&temp, &self.file)
        })();
        let _ = std::fs::remove_file(&temp);
        write.map_err(|e| Failure::new(500, e.to_string()))?;
        let sorted = sorted_likes(likes.clone());
        *self.state.lock() = Some(Arc::new(likes));
        Ok(sorted)
    }
}
