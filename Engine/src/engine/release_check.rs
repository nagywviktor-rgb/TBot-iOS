use super::{credentials, json_error, Shared};
use axum::{
    extract::State,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use chrono::{NaiveDate, Utc};
use futures::{future::BoxFuture, FutureExt};
use indexmap::IndexMap;
use parking_lot::Mutex;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

const MAX_BATCH: usize = 80;
const MAX_PENDING: usize = 160;
const MAX_MEMORY: usize = 1200;
const DAY: i64 = 86_400;

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq, Hash)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Title {
    id: u64,
    media_type: String,
}
impl Title {
    fn valid(&self) -> bool {
        self.id > 0
            && self.id <= 2_147_483_647
            && matches!(self.media_type.as_str(), "movie" | "tv")
    }
    fn key(&self) -> String {
        format!("{}:{}", self.media_type, self.id)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Evidence {
    country: String,
    format: String,
    source: String,
    date: Option<String>,
    providers: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    title: Title,
    checked_at: i64,
    last_successful_at: Option<i64>,
    offers_checked_at: Option<i64>,
    releases_checked_at: Option<i64>,
    complete: bool,
    issues: Vec<String>,
    offers: Vec<Evidence>,
    releases: Vec<Evidence>,
    #[serde(default)]
    upcoming: Vec<Evidence>,
    #[serde(default)]
    dates_version: u8,

    #[serde(default)]
    evidence_version: u8,

    previous_offer: Option<Evidence>,
    previous_offer_at: Option<i64>,

    #[serde(default, skip_serializing_if = "String::is_empty")]
    token_digest: String,
}

fn token_digest(token: &str) -> String {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        hex::encode(Sha256::digest(trimmed.as_bytes()))
    }
}
impl Record {
    fn uncertain_buy(
        &self,
        offer: &Evidence,
        observed_at: Option<i64>,
        is_current_offer: bool,
    ) -> bool {
        if offer.format != "Digital purchase" {
            return false;
        }
        let Some(day) = observed_at
            .and_then(|at| chrono::DateTime::from_timestamp(at, 0))
            .map(|at| at.date_naive().to_string())
        else {
            return false;
        };
        let same_digital = |e: &&Evidence| e.country == offer.country && e.format == "Digital";
        let future = |e: &Evidence| e.date.as_deref().is_some_and(|d| d > day.as_str());
        if self
            .releases
            .iter()
            .filter(same_digital)
            .any(|e| e.date.as_deref().is_some_and(|d| d <= day.as_str()))
        {
            return false;
        }
        if self.upcoming.iter().filter(same_digital).any(&future) {
            return true;
        }

        let releases_unverified = is_current_offer
            && self.title.media_type == "movie"
            && self.releases_checked_at.is_none()
            && !self.complete;
        self.offers.iter().all(|o| o.format == "Digital purchase")
            && self.releases.iter().all(future)
            && (releases_unverified
                || self
                    .upcoming
                    .iter()
                    .any(|e| e.format == "Digital" && future(e)))
    }
    fn empty(title: Title) -> Self {
        Self {
            title,
            checked_at: 0,
            last_successful_at: None,
            offers_checked_at: None,
            releases_checked_at: None,
            complete: false,
            issues: vec![],
            offers: vec![],
            releases: vec![],
            upcoming: vec![],
            dates_version: 1,
            evidence_version: 1,
            previous_offer: None,
            previous_offer_at: None,
            token_digest: String::new(),
        }
    }
    fn fresh_for(&self, now: i64, current_digest: &str) -> bool {
        if !self.complete && self.token_digest != current_digest {
            return false;
        }
        if self.title.media_type == "movie" && self.dates_version != 1 {
            return false;
        }

        let today = chrono::DateTime::from_timestamp(now, 0)
            .unwrap_or_default()
            .date_naive()
            .to_string();
        if self.complete
            && self
                .upcoming
                .iter()
                .any(|e| e.date.as_deref().is_some_and(|d| d <= today.as_str()))
        {
            return false;
        }

        let ttl = if !self.complete { 300 } else { DAY };
        self.checked_at > 0 && now >= self.checked_at && now - self.checked_at < ttl
    }

    fn value_for(&self, now: i64, checking: bool, current_digest: &str) -> Value {
        let current = self.offers_checked_at == Some(self.checked_at)
            && now - self.checked_at < DAY
            && now >= self.checked_at;
        let documented = !self.releases.is_empty()
            || self
                .previous_offer
                .as_ref()
                .is_some_and(|e| !self.uncertain_buy(e, self.previous_offer_at, false));
        let today = chrono::DateTime::from_timestamp(now, 0)
            .unwrap_or_default()
            .date_naive()
            .to_string();
        let release_date = self.releases.iter().filter_map(|e| e.date.as_deref()).min();
        let upcoming: Vec<_> = self
            .upcoming
            .iter()
            .filter(|e| e.date.as_deref().is_some_and(|d| d > today.as_str()))
            .collect();
        let next_release_date = upcoming.iter().filter_map(|e| e.date.as_deref()).min();
        let available = current
            && self
                .offers
                .iter()
                .any(|e| !self.uncertain_buy(e, self.offers_checked_at, true));
        let listed_date = if current && !available && !documented && !self.offers.is_empty() {
            let digital = || upcoming.iter().filter(|e| e.format == "Digital");
            digital()
                .filter(|e| self.offers.iter().any(|o| o.country == e.country))
                .filter_map(|e| e.date.as_deref())
                .min()
                .or_else(|| digital().filter_map(|e| e.date.as_deref()).min())
        } else {
            None
        };
        let status = if listed_date.is_some() {
            "listed"
        } else if available {
            "digital"
        } else if documented {
            "recorded"
        } else if next_release_date.is_some() {
            "upcoming"
        } else if current && !self.offers.is_empty() {
            if checking {
                "checking"
            } else {
                "incomplete"
            }
        } else if checking && self.checked_at == 0 {
            "checking"
        } else if self.complete {
            "unconfirmed"
        } else {
            "incomplete"
        };
        let mut v = serde_json::to_value(self).unwrap();
        if let Some(obj) = v.as_object_mut() {
            obj.remove("tokenDigest");
        }

        for (value, offer) in v["offers"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .zip(&self.offers)
        {
            value["uncertain"] = json!(self.uncertain_buy(offer, self.offers_checked_at, true));
        }
        v["key"] = json!(self.title.key());
        v["scope"] = json!(if self.title.media_type == "tv" {
            "series"
        } else {
            "movie"
        });
        v["status"] = json!(status);
        v["checking"] = json!(checking);
        v["stale"] = json!(!self.fresh_for(now, current_digest));
        v["offersCurrent"] = json!(current);
        v["hasDocumentedRelease"] = json!(documented);
        v["releaseDate"] = json!(release_date);
        v["nextReleaseDate"] = json!(next_release_date);
        v["upcoming"] = json!(upcoming);
        v["listedReleaseDate"] = json!(listed_date);
        v
    }
}

fn country(s: &str) -> bool {
    s.len() == 2 && s.bytes().all(|b| b.is_ascii_uppercase())
}
fn response_identity(v: &Value, title: &Title) -> Result<(), String> {
    if v.get("id").is_some_and(|id| id.as_u64() != Some(title.id)) {
        return Err("Release evidence returned a different title identity.".into());
    }
    Ok(())
}
fn parse_offers(v: &Value) -> Result<Vec<Evidence>, String> {
    let countries = v
        .get("results")
        .and_then(Value::as_object)
        .ok_or("Availability returned an incomplete response.")?;
    let mut out = vec![];
    for (code, entry) in countries {
        if !country(code) || !entry.is_object() {
            return Err("Availability returned invalid country data.".into());
        }
        for (kind, label) in [
            ("flatrate", "Subscription"),
            ("free", "Free streaming"),
            ("ads", "Streaming with ads"),
            ("rent", "Digital rental"),
            ("buy", "Digital purchase"),
        ] {
            let Some(providers) = entry.get(kind) else {
                continue;
            };
            let providers = providers
                .as_array()
                .ok_or("Availability returned invalid offers.")?;
            if providers.is_empty() {
                continue;
            }
            let mut names = vec![];
            for provider in providers {
                let name = provider
                    .get("provider_name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Availability returned an unnamed provider.")?;
                names.push(name.chars().take(200).collect());
            }
            out.push(Evidence {
                country: code.clone(),
                format: label.into(),
                source: "JustWatch via TMDB".into(),
                date: None,
                providers: names,
            });
        }
    }
    Ok(out)
}
fn parse_releases(v: &Value, today: NaiveDate) -> Result<(Vec<Evidence>, Vec<Evidence>), String> {
    let countries = v
        .get("results")
        .and_then(Value::as_array)
        .ok_or("Release history returned an incomplete response.")?;
    let mut out = vec![];
    for entry in countries {
        let code = entry
            .get("iso_3166_1")
            .and_then(Value::as_str)
            .filter(|s| country(s))
            .ok_or("Release history returned invalid country data.")?;
        let dates = entry
            .get("release_dates")
            .and_then(Value::as_array)
            .ok_or("Release history returned invalid dates.")?;
        for row in dates {
            let kind = row
                .get("type")
                .and_then(Value::as_u64)
                .ok_or("Release history returned an invalid release type.")?;
            let format = match kind {
                4 => "Digital",
                5 => "Physical",
                6 => "TV broadcast",
                _ => continue,
            };
            let raw = row
                .get("release_date")
                .and_then(Value::as_str)
                .unwrap_or("");

            let date = if raw.len() == 10 {
                NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok()
            } else {
                chrono::DateTime::parse_from_rfc3339(raw)
                    .ok()
                    .map(|d| d.date_naive())
            };
            let Some(date) = date else {
                return Err("Release history returned an invalid release date.".into());
            };
            if out.iter().any(|e: &Evidence| {
                e.country == code
                    && e.format == format
                    && e.date.as_deref() == Some(&date.to_string())
            }) {
                continue;
            }
            out.push(Evidence {
                country: code.into(),
                format: format.into(),
                source: "TMDB release dates".into(),
                date: Some(date.to_string()),
                providers: vec![],
            });
        }
    }
    out.sort_by(|a, b| a.date.cmp(&b.date).then(a.country.cmp(&b.country)));
    let today = today.to_string();
    Ok(out
        .into_iter()
        .partition(|e| e.date.as_deref().is_some_and(|d| d <= today.as_str())))
}

#[derive(Clone)]
struct Store {
    path: PathBuf,
    connection: Arc<Mutex<Option<Connection>>>,
}
impl Store {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            connection: Arc::default(),
        }
    }
    fn open(&self) -> Result<Connection, String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|_| "Could not create the release cache.".to_string())?;
        }
        let c = Connection::open(&self.path)
            .map_err(|_| "Could not open the release cache.".to_string())?;
        c.busy_timeout(Duration::from_secs(3))
            .map_err(|e| e.to_string())?;
        c.execute_batch("CREATE TABLE IF NOT EXISTS release_checks_v1 (key TEXT PRIMARY KEY, record TEXT NOT NULL)").map_err(|e| e.to_string())?;
        Ok(c)
    }
    fn with<T>(&self, work: impl FnOnce(&Connection) -> Result<T, String>) -> Result<T, String> {
        let mut connection = self.connection.lock();
        if connection.is_none() {
            *connection = Some(self.open()?);
        }
        let result = work(connection.as_ref().expect("connection opened above"));
        if result.is_err() {
            *connection = None;
        }
        result
    }
    async fn load(&self, titles: Vec<Title>) -> Result<HashMap<String, Record>, String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            this.with(|c| {
                let sql = format!(
                    "SELECT key, record FROM release_checks_v1 WHERE key IN ({})",
                    vec!["?"; titles.len()].join(",")
                );
                let mut stmt = c.prepare(&sql).map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map(
                        rusqlite::params_from_iter(titles.iter().map(Title::key)),
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                    )
                    .map_err(|e| e.to_string())?;
                let mut out = HashMap::new();
                for row in rows {
                    let (key, raw) = row.map_err(|e| e.to_string())?;
                    if let Ok(record) = serde_json::from_str::<Record>(&raw) {
                        if record.title.valid() && record.title.key() == key {
                            let record = if record.evidence_version == 1 {
                                record
                            } else {
                                Record::empty(record.title)
                            };
                            out.insert(key, record);
                        }
                    }
                }
                Ok(out)
            })
        })
        .await
        .map_err(|e| e.to_string())?
    }
    async fn save(&self, record: Record) -> Result<(), String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            this.with(|c| {
                c.execute(
                    "INSERT OR REPLACE INTO release_checks_v1(key,record) VALUES (?1,?2)",
                    params![record.title.key(), serde_json::to_string(&record).unwrap()],
                )
                .map_err(|e| e.to_string())?;
                Ok(())
            })
        })
        .await
        .map_err(|e| e.to_string())?
    }
    async fn expire_incomplete(&self) -> Result<(), String> {
        if self.connection.lock().is_none() && !self.path.exists() {
            return Ok(());
        }
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.with(|c| {
            let mut stmt = c.prepare("SELECT key, record FROM release_checks_v1 WHERE record NOT LIKE '%\"complete\":true%'").map_err(|e| e.to_string())?;
            let rows: Vec<(String, String)> = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(|e| e.to_string())?
                .filter_map(Result::ok)
                .collect();
            drop(stmt);
            for (key, raw) in rows {
                let Ok(mut record) = serde_json::from_str::<Record>(&raw) else { continue };
                if record.complete || record.checked_at == 0 { continue; }
                record.checked_at = 0;
                c.execute(
                    "INSERT OR REPLACE INTO release_checks_v1(key,record) VALUES (?1,?2)",
                    params![key, serde_json::to_string(&record).unwrap()],
                ).map_err(|e| e.to_string())?;
            }
            Ok(())
        })).await.map_err(|e| e.to_string())?
    }
}

#[derive(Clone, Debug)]
struct Failure {
    message: String,
    retry_after: Option<Duration>,
}
const RATE_LIMITED: &str = "TMDB is rate limited. Checks will resume later.";
impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            message,
            retry_after: None,
        }
    }
}
type Fetch = Arc<dyn Fn(String) -> BoxFuture<'static, Result<Value, Failure>> + Send + Sync>;
#[derive(Default)]
struct Cache {
    memory: IndexMap<String, Record>,
    pending: HashMap<String, u64>,
    forced_at: HashMap<String, i64>,
    generation: u64,
    token_digest: String,
}
#[derive(Default)]
struct Selection {
    records: Vec<(Record, bool)>,
    launches: Vec<(String, u64, Record)>,
    token_digest: String,
}
impl Cache {
    fn remember(&mut self, key: String, record: Record) {
        self.memory.shift_remove(&key);
        self.memory.insert(key, record);
        while self.memory.len() > MAX_MEMORY {
            self.memory.shift_remove_index(0);
        }
    }
    fn admit(&mut self, key: &str, record: &Record, now: i64, force: bool) -> Option<u64> {
        if (!force && record.fresh_for(now, &self.token_digest))
            || self.pending.contains_key(key)
            || self.pending.len() >= MAX_PENDING
        {
            return None;
        }
        if force {
            self.forced_at
                .retain(|_, ts| now >= *ts && now.saturating_sub(*ts) < 10);
            if self.forced_at.contains_key(key) || self.forced_at.len() >= MAX_PENDING {
                return None;
            }
            self.forced_at.insert(key.to_string(), now);
        }
        self.generation = self.generation.wrapping_add(1);
        self.pending.insert(key.to_string(), self.generation);
        Some(self.generation)
    }
    fn select(
        &mut self,
        titles: &[Title],
        forced: &HashSet<String>,
        mut records: HashMap<String, Record>,
        now: i64,
    ) -> Selection {
        for title in titles {
            if let Some(record) = self.memory.get(&title.key()) {
                records.insert(title.key(), record.clone());
            }
        }
        let mut selected = Selection {
            token_digest: self.token_digest.clone(),
            ..Default::default()
        };
        for title in titles {
            let key = title.key();
            let record = records
                .remove(&key)
                .unwrap_or_else(|| Record::empty(title.clone()));
            if record.fresh_for(now, &self.token_digest) {
                self.remember(key.clone(), record.clone());
            }
            if let Some(generation) = self.admit(&key, &record, now, forced.contains(&key)) {
                selected
                    .launches
                    .push((key.clone(), generation, record.clone()));
            }
            selected
                .records
                .push((record, self.pending.contains_key(&key)));
        }
        selected
    }
}

struct Service {
    store: Store,
    fetch: Fetch,
    cache: Mutex<Cache>,
    slots: Semaphore,
    pacing: tokio::sync::Mutex<Instant>,
    cooldown: Mutex<Option<Instant>>,

    commits: tokio::sync::Mutex<()>,

    token: Mutex<Option<String>>,
}
impl Service {
    fn new(path: PathBuf, fetch: Fetch) -> Arc<Self> {
        Arc::new(Self {
            store: Store::new(path),
            fetch,
            cache: Mutex::new(Cache::default()),
            slots: Semaphore::new(4),
            pacing: tokio::sync::Mutex::new(Instant::now()),
            cooldown: Mutex::new(None),
            commits: tokio::sync::Mutex::new(()),
            token: Mutex::new(None),
        })
    }
    async fn sync_token(&self, token: &str) {
        if self.token.lock().as_deref() == Some(token) {
            return;
        }
        let _commit = self.commits.lock().await;
        if self.token.lock().as_deref() == Some(token) {
            return;
        }
        *self.cooldown.lock() = None;
        let digest = token_digest(token);
        {
            let mut cache = self.cache.lock();
            cache.token_digest = digest;
            for record in cache.memory.values_mut() {
                if !record.complete {
                    record.checked_at = 0;
                }
            }
            cache.pending.clear();
            cache.forced_at.clear();
        }
        let _ = self.store.expire_incomplete().await;

        *self.token.lock() = Some(token.to_string());
    }
    async fn request(&self, path: String) -> Result<Value, String> {
        let mut next = self.pacing.lock().await;
        if self
            .cooldown
            .lock()
            .is_some_and(|until| until > Instant::now())
        {
            return Err(RATE_LIMITED.into());
        }
        tokio::time::sleep_until((*next).into()).await;
        if self
            .cooldown
            .lock()
            .is_some_and(|until| until > Instant::now())
        {
            return Err(RATE_LIMITED.into());
        }
        let digest = self.cache.lock().token_digest.clone();
        *next = Instant::now() + Duration::from_millis(175);
        drop(next);
        let result = (self.fetch)(path).await;
        if let Err(Failure {
            retry_after: Some(delay),
            ..
        }) = &result
        {
            if self.cache.lock().token_digest == digest {
                let now = Instant::now();
                let until = now
                    .checked_add(*delay)
                    .unwrap_or_else(|| now + Duration::from_secs(60));
                let mut cooldown = self.cooldown.lock();
                *cooldown = Some(cooldown.map_or(until, |existing| existing.max(until)));
            }
        }
        result.map_err(|e| e.message)
    }
    async fn refresh(&self, mut r: Record) -> Record {
        let digest = self.cache.lock().token_digest.clone();
        r.issues.clear();

        if r.previous_offer
            .as_ref()
            .is_some_and(|e| r.uncertain_buy(e, r.previous_offer_at, false))
        {
            r.previous_offer = None;
            r.previous_offer_at = None;
        }
        let now = Utc::now();
        let path = format!("/{}/{}", r.title.media_type, r.title.id);
        match self
            .request(format!("{path}/watch/providers"))
            .await
            .and_then(|v| {
                response_identity(&v, &r.title)?;
                parse_offers(&v)
            }) {
            Ok(offers) => {
                r.offers = offers;
                r.offers_checked_at = Some(now.timestamp());
            }
            Err(error) => r.issues.push(error),
        }
        if r.title.media_type == "movie" {
            match self
                .request(format!("{path}/release_dates"))
                .await
                .and_then(|v| {
                    response_identity(&v, &r.title)?;
                    parse_releases(&v, now.date_naive())
                }) {
                Ok((releases, upcoming)) => {
                    for release in releases {
                        if !r.releases.iter().any(|old| {
                            old.country == release.country
                                && old.format == release.format
                                && old.date == release.date
                        }) {
                            r.releases.push(release);
                        }
                    }

                    r.upcoming = upcoming;
                    r.releases_checked_at = Some(now.timestamp());
                }
                Err(error) => r.issues.push(error),
            }
        }
        r.checked_at = now.timestamp();
        r.complete = r.issues.is_empty();
        r.dates_version = 1;

        if r.previous_offer
            .as_ref()
            .is_some_and(|e| r.uncertain_buy(e, r.previous_offer_at, false))
        {
            r.previous_offer = None;
            r.previous_offer_at = None;
        }
        if r.offers_checked_at == Some(r.checked_at)
            && (r.title.media_type == "tv" || r.releases_checked_at == Some(r.checked_at))
        {
            let best = r
                .offers
                .iter()
                .find(|e| e.format != "Digital purchase")
                .or_else(|| {
                    r.offers
                        .iter()
                        .find(|e| !r.uncertain_buy(e, r.offers_checked_at, true))
                });
            if let Some(best) = best {
                if best.format != "Digital purchase"
                    || r.previous_offer
                        .as_ref()
                        .is_none_or(|prev| prev.format == "Digital purchase")
                {
                    r.previous_offer = Some(best.clone());
                    r.previous_offer_at = Some(r.checked_at);
                }
            }
        }
        if r.complete {
            r.last_successful_at = Some(now.timestamp());
            r.token_digest.clear();
        } else {
            r.token_digest = digest;
        }
        r
    }
    async fn batch(
        self: &Arc<Self>,
        titles: Vec<Title>,
        forced: HashSet<String>,
    ) -> Result<Value, String> {
        // A manual refresh bypasses freshness only, never the provider's backoff.
        let forced = if self
            .cooldown
            .lock()
            .is_some_and(|until| until > Instant::now())
        {
            HashSet::new()
        } else {
            forced
        };
        let resident = {
            let mut cache = self.cache.lock();
            if titles
                .iter()
                .all(|title| cache.memory.contains_key(&title.key()))
            {
                Some(cache.select(&titles, &forced, HashMap::new(), Utc::now().timestamp()))
            } else {
                None
            }
        };
        let selected = match resident {
            Some(selected) => selected,
            None => {
                let _publication = self.commits.lock().await;

                let mut records: HashMap<String, Record> = {
                    let cache = self.cache.lock();
                    titles
                        .iter()
                        .filter_map(|t| cache.memory.get(&t.key()).map(|r| (t.key(), r.clone())))
                        .collect()
                };
                let missing: Vec<Title> = titles
                    .iter()
                    .filter(|t| !records.contains_key(&t.key()))
                    .cloned()
                    .collect();
                if !missing.is_empty() {
                    for (key, record) in self.store.load(missing).await? {
                        records.entry(key).or_insert(record);
                    }
                }

                let mut cache = self.cache.lock();
                cache.select(&titles, &forced, records, Utc::now().timestamp())
            }
        };
        for (key, generation, record) in selected.launches {
            let service = self.clone();
            tokio::spawn(async move {
                let _permit = service
                    .slots
                    .acquire()
                    .await
                    .expect("release queue stays open");
                if service.cache.lock().pending.get(&key) != Some(&generation) {
                    return;
                }
                let record = service.refresh(record).await;
                service.commit(key, generation, record).await;
            });
        }
        let now = Utc::now().timestamp();
        let digest = selected.token_digest;
        let items: Vec<_> = selected
            .records
            .into_iter()
            .map(|(record, checking)| record.value_for(now, checking, &digest))
            .collect();
        Ok(json!({ "items": items }))
    }
    async fn commit(&self, key: String, generation: u64, mut record: Record) {
        let _commit = self.commits.lock().await;
        if self.cache.lock().pending.get(&key) != Some(&generation) {
            return;
        }
        let save_failed = self.store.save(record.clone()).await.is_err();
        let mut cache = self.cache.lock();
        if cache.pending.get(&key) != Some(&generation) {
            return;
        }
        if save_failed {
            record.complete = false;
            record.token_digest = cache.token_digest.clone();
            record
                .issues
                .push("Could not save this check locally.".into());
        }

        cache.remember(key.clone(), record);
        cache.pending.remove(&key);
    }
}

struct ReleaseState(Arc<Service>);

fn state(engine: &Shared) -> Arc<Service> {
    if let Some(state) = engine.existing_ext::<ReleaseState>() {
        return state.0.clone();
    }
    // Subscribe before entering ext(), which holds the extension map lock.
    let mut changes = credentials::subscribe(engine);
    let initial_token = credentials::tmdb_read_token(engine);
    engine
        .ext(|| {
            let weak = Arc::downgrade(engine);
            let fetch: Fetch = Arc::new(move |endpoint| {
                let weak = weak.clone();
                async move {
                    let engine = weak
                        .upgrade()
                        .ok_or_else(|| Failure::from("TBot is closing.".to_string()))?;
                    let token = credentials::tmdb_read_token(&engine);
                    if token.is_empty() {
                        return Err("Connect TMDB in Settings > General > Connections."
                            .to_string()
                            .into());
                    }
                    let url = url::Url::parse(&super::tmdb::api_url(&engine, &endpoint)).unwrap();
                    let client = engine
                        .net
                        .client(&url, None)
                        .await
                        .map_err(|_| Failure::from("Could not connect to TMDB.".to_string()))?;
                    let response = client
                        .get(url)
                        .bearer_auth(token)
                        .timeout(Duration::from_secs(10))
                        .send()
                        .await
                        .map_err(|_| {
                            Failure::from(
                                "TMDB did not respond. Check your connection.".to_string(),
                            )
                        })?;
                    let status = response.status();
                    if status.as_u16() == 429 {
                        let raw = response
                            .headers()
                            .get("retry-after")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        let seconds = raw
                            .parse::<u64>()
                            .ok()
                            .or_else(|| {
                                chrono::DateTime::parse_from_rfc2822(raw).ok().map(|date| {
                                    (date.timestamp() - Utc::now().timestamp()).max(1) as u64
                                })
                            })
                            .unwrap_or(60)
                            .max(1);
                        return Err(Failure {
                            message: RATE_LIMITED.into(),
                            retry_after: Some(Duration::from_secs(seconds)),
                        });
                    }
                    if !status.is_success() {
                        return Err(format!("TMDB check failed ({}).", status.as_u16()).into());
                    }
                    let body = super::tmdb::read_capped(response, super::tmdb::MAX_BODY)
                        .await
                        .map_err(|_| {
                            Failure::from("TMDB returned an incomplete response.".to_string())
                        })?;
                    serde_json::from_slice(&body)
                        .map_err(|_| "TMDB returned an incomplete response.".to_string().into())
                }
                .boxed()
            });
            let service =
                Service::new(engine.paths.data.join("cache/release-checks.sqlite"), fetch);
            *service.token.lock() = Some(initial_token.clone());
            service.cache.lock().token_digest = token_digest(&initial_token);
            let watcher = Arc::downgrade(&service);
            let engine_weak = Arc::downgrade(engine);
            tokio::spawn(async move {
                loop {
                    let relevant = match changes.recv().await {
                        Ok(id) => id == "tmdb",
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
                        Err(_) => break,
                    };
                    if !relevant {
                        continue;
                    }
                    let (Some(service), Some(engine)) = (watcher.upgrade(), engine_weak.upgrade())
                    else {
                        break;
                    };
                    let token = credentials::tmdb_read_token(&engine);
                    service.sync_token(&token).await;
                }
            });
            ReleaseState(service)
        })
        .0
        .clone()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    titles: Vec<Title>,
    #[serde(default, rename = "forceKeys")]
    force_keys: Vec<String>,
}
async fn batch(State(engine): State<Shared>, Json(body): Json<Batch>) -> Response {
    if body.titles.is_empty()
        || body.force_keys.len() > body.titles.len()
        || body.titles.len() > MAX_BATCH
        || body.titles.iter().any(|t| !t.valid())
    {
        return json_error(
            http::StatusCode::BAD_REQUEST,
            "Supply 1–80 movie or TV series IDs.",
        );
    }
    let mut seen = HashSet::new();
    let titles = body
        .titles
        .into_iter()
        .filter(|t| seen.insert(t.key()))
        .collect();
    if body.force_keys.iter().any(|key| !seen.contains(key)) {
        return json_error(
            http::StatusCode::BAD_REQUEST,
            "Refresh keys must belong to the requested titles.",
        );
    }
    let service = state(&engine);
    service
        .sync_token(&credentials::tmdb_read_token(&engine))
        .await;
    match service
        .batch(titles, body.force_keys.into_iter().collect())
        .await
    {
        Ok(value) => Json(value).into_response(),
        Err(_) => json_error(
            http::StatusCode::SERVICE_UNAVAILABLE,
            "The local release cache could not be read.",
        ),
    }
}
pub fn routes() -> Router<Shared> {
    Router::new().route("/api/release-check/batch", post(batch))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn force_only_selected_keys_once_and_respect_pending() {
        let titles = [
            Title {
                id: 1,
                media_type: "tv".to_owned(),
            },
            Title {
                id: 2,
                media_type: "tv".to_owned(),
            },
        ];
        let mut cache = Cache::default();
        let now = 1700000000;
        for title in &titles {
            let mut record = Record::empty(title.clone());
            record.complete = true;
            record.checked_at = now;
            assert!(record.fresh_for(now + 5, ""));
            cache.remember(title.key(), record);
        }
        let forced = HashSet::from([titles[1].key()]);
        assert!(cache
            .select(&titles, &HashSet::new(), HashMap::new(), now + 5)
            .launches
            .is_empty());
        let batch = cache.select(&titles, &forced, HashMap::new(), now + 5);
        assert_eq!(batch.launches.len(), 1);
        assert_eq!(batch.launches[0].0, titles[1].key());
        assert!(cache
            .select(&titles, &forced, HashMap::new(), now + 6)
            .launches
            .is_empty());
        cache.pending.clear();
        assert!(cache
            .select(&titles, &forced, HashMap::new(), now + 7)
            .launches
            .is_empty());
        assert_eq!(
            cache
                .select(&titles, &forced, HashMap::new(), now + 21)
                .launches
                .len(),
            1
        );
    }
}
