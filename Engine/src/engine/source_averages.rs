pub(crate) use super::native_shared::truthy;
use super::{shared, Shared};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone)]
pub struct Files {
    pub store: PathBuf,
    pub history: PathBuf,
    pub bench_latest: PathBuf,
}

impl Files {
    pub fn for_engine(engine: &Shared) -> Self {
        Files {
            store: engine.paths.engine.join("source-search-stats.json"),
            history: engine.paths.engine.join("live-search-history.jsonl"),
            bench_latest: engine
                .paths
                .root
                .join("logs")
                .join("source-bench")
                .join("LATEST.txt"),
        }
    }
}

pub struct AveragesStore {
    files: Files,
    mem: Mutex<Option<Vec<Value>>>,
    seeded: AtomicBool,
}

fn js(path: &str, args: Value) -> Result<Value, String> {
    shared::call_blocking(path, args)
}

fn window() -> Result<usize, String> {
    Ok(js("source-averages.WINDOW", json!([]))?
        .as_u64()
        .unwrap_or(100) as usize)
}

fn source_names() -> Result<Vec<String>, String> {
    Ok(js("source-averages.SOURCE_NAMES", json!([]))?
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default())
}

fn has_id(value: &Value) -> bool {
    match value {
        Value::Array(items) => !items.is_empty(),
        other => truthy(other),
    }
}

const RING_FIELDS: &[&str] = &["id", "searchId", "sources", "startedAt", "finishedAt"];

struct RingRecord(Map<String, Value>);

impl<'de> serde::Deserialize<'de> for RingRecord {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> serde::de::Visitor<'de> for Fields {
            type Value = RingRecord;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<RingRecord, A::Error> {
                let mut kept = Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if RING_FIELDS.contains(&key.as_str()) {
                        kept.insert(key, map.next_value()?);
                    } else {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(RingRecord(kept))
            }
        }
        deserializer.deserialize_map(Fields)
    }
}

fn read_jsonl_ring(
    path: &Path,
    limit: usize,
    id_of: fn(&Map<String, Value>) -> Value,
    compact: &dyn Fn(&Value) -> Result<Value, String>,
) -> Result<Vec<Value>, String> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
    };
    let mut ring: VecDeque<Value> = VecDeque::new();
    let handle = |line: &str, ring: &mut VecDeque<Value>| {
        if line.trim().is_empty() {
            return;
        }
        let Ok(RingRecord(record)) = serde_json::from_str::<RingRecord>(line.trim()) else {
            return;
        };
        if !has_id(&id_of(&record)) {
            return;
        }
        ring.push_back(Value::Object(record));
        if ring.len() > limit {
            ring.pop_front();
        }
    };

    let mut reader = std::io::BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        match std::io::BufRead::read_until(&mut reader, b'\n', &mut line) {
            Ok(0) => break,
            Err(error) => return Err(format!("could not read {}: {error}", path.display())),
            Ok(_) => handle(&String::from_utf8_lossy(&line), &mut ring),
        }
    }
    let mut first_error = None;
    let rows: Vec<Value> = ring
        .iter()
        .filter_map(|record| {
            compact(record)
                .map_err(|error| first_error.get_or_insert(error).clone())
                .ok()
        })
        .collect();
    if rows.is_empty() {
        if let Some(error) = first_error {
            return Err(error);
        }
    }
    Ok(rows
        .into_iter()
        .filter(|row| {
            row.get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.is_empty())
        })
        .collect())
}

fn history_id(record: &Map<String, Value>) -> Value {
    record.get("id").cloned().unwrap_or(Value::Null)
}

fn bench_id(record: &Map<String, Value>) -> Value {
    match record.get("searchId") {
        Some(v) if truthy(v) => v.clone(),
        _ => record.get("id").cloned().unwrap_or(Value::Null),
    }
}

fn or_null(record: &Value, keys: &[&str]) -> Value {
    for key in keys {
        if let Some(v) = record.get(*key) {
            if truthy(v) {
                return v.clone();
            }
        }
    }
    Value::Null
}

fn compact_history_line(record: &Value) -> Result<Value, String> {
    let sources = js(
        "source-averages.snapshotFromHistorySources",
        json!([record.get("sources").cloned().unwrap_or(Value::Null)]),
    )?;
    let at = or_null(record, &["finishedAt", "startedAt"]);
    js(
        "source-averages.compactHuntRecord",
        json!([
            record.get("id").cloned().unwrap_or(Value::Null),
            at,
            sources
        ]),
    )
}

fn compact_bench_line(record: &Value) -> Result<Value, String> {
    let sources = js(
        "source-averages.snapshotFromHuntSources",
        json!([record.get("sources").cloned().unwrap_or(Value::Null)]),
    )?;
    let id = or_null(record, &["searchId", "id"]);
    let at = or_null(record, &["finishedAt"]);
    js(
        "source-averages.compactHuntRecord",
        json!([id, at, sources]),
    )
}

impl AveragesStore {
    pub fn new(files: Files) -> Self {
        AveragesStore {
            files,
            mem: Mutex::new(None),
            seeded: AtomicBool::new(false),
        }
    }

    fn save(&self, hunts: &[Value]) {
        let text = json!({ "version": 1, "hunts": hunts }).to_string();
        let temp = self.files.store.with_extension("json.tmp");
        let written = std::fs::write(&temp, text).and_then(|_| {
            std::fs::rename(&temp, &self.files.store).or_else(|_| {
                std::thread::sleep(std::time::Duration::from_millis(200));
                std::fs::rename(&temp, &self.files.store)
            })
        });
        if let Err(error) = written {
            let _ = std::fs::remove_file(&temp);
            crate::log::log(format!(
                "[source-averages] could not save {}: {error}",
                self.files.store.display()
            ));
        }
    }

    fn set_aside(&self) -> Result<(), String> {
        let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
        let aside = self
            .files
            .store
            .with_extension(format!("json.corrupt-{stamp}"));
        std::fs::rename(&self.files.store, &aside).map_err(|error| {
            format!(
                "could not move aside {}: {error}",
                self.files.store.display()
            )
        })?;
        crate::log::log(format!(
            "[source-averages] {} could not be parsed; kept it as {}",
            self.files.store.display(),
            aside.display()
        ));
        Ok(())
    }

    fn load(&self, mem: &mut Option<Vec<Value>>) -> Result<(), String> {
        if mem.is_some() {
            return Ok(());
        }

        let raw = match std::fs::read_to_string(&self.files.store) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(raw) if raw.get("hunts").is_some_and(Value::is_array) => Some(raw),
                _ => {
                    self.set_aside()?;
                    None
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(format!(
                    "could not read {}: {error}",
                    self.files.store.display()
                ))
            }
        };
        if let Some(raw) = raw {
            if let Some(hunts) = raw.get("hunts").and_then(Value::as_array) {
                let window = window()?;
                let names = source_names()?;
                let start = hunts.len().saturating_sub(window);
                let kept: Vec<Value> = hunts[start..]
                    .iter()
                    .map(|hunt| {
                        let mut out = hunt.as_object().cloned().unwrap_or_default();
                        let filtered: Map<String, Value> = hunt
                            .get("sources")
                            .and_then(Value::as_object)
                            .map(|s| {
                                s.iter()
                                    .filter(|(name, _)| names.contains(name))
                                    .map(|(k, v)| (k.clone(), v.clone()))
                                    .collect()
                            })
                            .unwrap_or_default();

                        out.insert("sources".into(), Value::Object(filtered));
                        Value::Object(out)
                    })
                    .collect();
                let next = json!({ "version": 1, "hunts": kept });

                #[allow(clippy::cmp_owned)]
                let changed = next.to_string() != raw.to_string();
                if changed {
                    self.save(&kept);
                }
                *mem = Some(kept);
                return Ok(());
            }
        }
        *mem = Some(Vec::new());
        Ok(())
    }

    fn overlay_bench(&self, hunts: Vec<Value>, window: usize) -> Result<Vec<Value>, String> {
        let Ok(latest) = std::fs::read_to_string(&self.files.bench_latest) else {
            return Ok(hunts);
        };
        let latest = latest.trim();
        if latest.is_empty() {
            return Ok(hunts);
        }
        let bench = read_jsonl_ring(
            &Path::new(latest).join("hunts.jsonl"),
            window * 2,
            bench_id,
            &compact_bench_line,
        )?;
        if bench.is_empty() {
            return Ok(hunts);
        }

        let mut by_id: std::collections::HashMap<String, Value> = Default::default();
        for row in bench {
            if let Some(id) = row.get("id").and_then(Value::as_str) {
                by_id.insert(id.to_string(), row.clone());
            }
        }
        hunts
            .into_iter()
            .map(|row| {
                let id = row
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                match by_id.get(&id) {
                    Some(overlay) => {
                        Ok(js("source-averages.overlayHunt", json!([[row], overlay]))?
                            .get(0)
                            .cloned()
                            .unwrap_or(Value::Null))
                    }
                    None => Ok(row),
                }
            })
            .collect()
    }

    pub fn ensure_seeded(&self) -> Result<(), String> {
        let mut mem = self.mem.lock();
        self.load(&mut mem)?;
        let hunts = mem.as_mut().expect("loaded");
        if self.seeded.load(Ordering::Relaxed) {
            return Ok(());
        }
        if !hunts.is_empty() {
            self.seeded.store(true, Ordering::Relaxed);
            return Ok(());
        }
        let window = window()?;
        let seeded = read_jsonl_ring(
            &self.files.history,
            window,
            history_id,
            &compact_history_line,
        )?;
        let seeded = self.overlay_bench(seeded, window)?;
        *hunts = seeded;
        self.save(hunts);

        self.seeded.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub fn payload(&self) -> Result<Value, String> {
        let mut mem = self.mem.lock();
        self.load(&mut mem)?;
        js(
            "source-averages.payloadFromHunts",
            json!([mem.as_ref().expect("loaded")]),
        )
    }

    pub fn record_hunt(&self, search_id: Value, sources: Value) -> Result<Value, String> {
        let mut mem = self.mem.lock();
        self.load(&mut mem)?;
        let snapshot = js("source-averages.snapshotFromHuntSources", json!([sources]))?;
        let now = chrono::Utc::now()
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
        let hunt = js(
            "source-averages.compactHuntRecord",
            json!([search_id, now, snapshot]),
        )?;
        let hunts = mem.as_mut().expect("loaded");
        if !hunt
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty())
        {
            return js("source-averages.payloadFromHunts", json!([hunts]));
        }
        let next = js("source-averages.pushHunt", json!([hunts, hunt]))?;
        *hunts = next.as_array().cloned().unwrap_or_default();
        self.save(hunts);
        js("source-averages.payloadFromHunts", json!([hunts]))
    }
}

pub fn store(engine: &Shared) -> std::sync::Arc<AveragesStore> {
    let files = Files::for_engine(engine);
    engine.ext(move || AveragesStore::new(files))
}
