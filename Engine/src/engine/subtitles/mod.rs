mod folders;
mod matching;
mod provider;
mod shows;

mod upload;

use super::{
    cloud::{self, api, safety, Cloud, Ctx},
    credentials, Shared,
};
use axum::{
    body::Bytes,
    extract::State,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use http::StatusCode;
use matching::Candidate;
pub(crate) use matching::Episode;
pub(crate) use matching::Identity;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
pub(crate) use shows::{episodes_fit, folder_episodes};
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

const KEY: &str = "english_subtitles_v1";
const MISSING_GIVE_UP_MS: i64 = 24 * 3600 * 1000;
const MAX_JOBS: usize = 20_000;
const PARALLEL_VIDEOS: usize = 3;
pub(super) fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

struct CachedSubtitle {
    temporary: std::path::PathBuf,
    destination: std::path::PathBuf,
    hash: String,
}
impl CachedSubtitle {
    fn stage(dir: &std::path::Path, hash: String, text: &str) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let staged = Self {
            temporary: dir.join(format!("{hash}-{:032x}.tmp", rand::random::<u128>())),
            destination: dir.join(format!("{hash}.srt")),
            hash,
        };
        std::fs::write(&staged.temporary, text)?;
        Ok(staged)
    }
    fn published(&self) -> bool {
        std::fs::read(&self.destination).is_ok_and(|bytes| digest(&bytes) == self.hash)
    }
    fn publish(self) -> std::io::Result<()> {
        if self.published() {
            return Ok(());
        }
        match std::fs::rename(&self.temporary, &self.destination) {
            Ok(()) => Ok(()),

            Err(_) if self.published() => Ok(()),
            Err(error) => Err(error),
        }
    }
}
impl Drop for CachedSubtitle {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.temporary);
    }
}
async fn cache_subtitle(
    dir: std::path::PathBuf,
    hash: String,
    text: String,
) -> Result<(), Failure> {
    tokio::task::spawn_blocking(move || CachedSubtitle::stage(&dir, hash, &text)?.publish())
        .await
        .map_err(|_| Failure::new("retry", "Could not save the local subtitle cache.", 300))?
        .map_err(|_| Failure::new("retry", "Could not save the local subtitle cache.", 300))
}
const MAX_RETRY_WAIT_SECS: u64 = 48 * 3600;
fn now() -> i64 {
    cloud::cooldown::system_now()
}
fn after_seconds(seconds: u64) -> i64 {
    let wait_ms = seconds.min(MAX_RETRY_WAIT_SECS).saturating_mul(1000) as i64;
    now().saturating_add(wait_ms)
}

#[derive(Clone, Debug)]
pub(super) struct Failure {
    state: String,
    message: String,
    seconds: u64,
}
impl Failure {
    fn new(state: &str, message: &str, seconds: u64) -> Self {
        Self {
            state: state.into(),
            message: message.into(),
            seconds,
        }
    }
}
impl From<cloud::CloudError> for Failure {
    fn from(e: cloud::CloudError) -> Self {
        if e.code == Some(cloud::session::CHANGED_CODE) {
            Self::new(
                "retry",
                "115 account changed; waiting for the original account.",
                60,
            )
        } else if e.is_cooldown() || e.rate_limited() {
            Self::new("retry", "115 is rate limited. Retrying later.", 300)
        } else {
            Self::new("retry", "Could not check 115. Retrying later.", 300)
        }
    }
}

#[derive(Clone)]
pub(super) struct Http {
    client_for: cloud::ClientFor,
    base: Option<String>,
}
impl Http {
    fn url(&self, logical: &str) -> Result<url::Url, Failure> {
        let u = url::Url::parse(logical)
            .map_err(|_| Failure::new("retry", "Invalid service URL.", 300))?;
        if let Some(base) = &self.base {
            return url::Url::parse(&format!(
                "{}/{}{}{}",
                base.trim_end_matches('/'),
                u.host_str().unwrap_or(""),
                u.path(),
                u.query().map(|q| format!("?{q}")).unwrap_or_default()
            ))
            .map_err(|_| Failure::new("retry", "Invalid fixture URL.", 300));
        }
        Ok(u)
    }
    async fn client(&self, url: url::Url) -> Result<reqwest::Client, Failure> {
        (self.client_for)(url)
            .await
            .map_err(|_| Failure::new("retry", "The network route is unavailable.", 60))
    }
    async fn json(
        &self,
        method: http::Method,
        logical: &str,
        headers: Vec<(&str, String)>,
        body: Option<Value>,
        query: Vec<(String, String)>,
    ) -> Result<Value, Failure> {
        let mut current = url::Url::parse(logical)
            .map_err(|_| Failure::new("retry", "Invalid subtitle provider URL.", 300))?;
        current.query_pairs_mut().extend_pairs(query);
        let origin = current.origin();
        let path = current.path().to_string();
        let mut seen = HashSet::new();
        let mut final_response = None;
        for _ in 0..4 {
            if !seen.insert(current.to_string()) {
                break;
            }
            let url = self.url(current.as_str())?;
            let client = self.client(url.clone()).await?;
            let mut req = client
                .request(method.clone(), url)
                .timeout(Duration::from_secs(25));
            for (key, value) in &headers {
                req = req.header(*key, value.as_str());
            }
            if let Some(body) = &body {
                req = req.json(body);
            }
            let started = std::time::Instant::now();
            let request = req
                .build()
                .map_err(|_| Failure::new("retry", "Invalid subtitle provider request.", 300))?;

            let response = super::search::http::execute_with_handshake_retry(
                &client,
                request,
                Duration::from_secs(25),
            )
            .await
            .map_err(|error| {
                let reason = if error.is_timeout() {
                    "timeout"
                } else if error.is_connect() {
                    "connection failure"
                } else {
                    "transport failure"
                };
                crate::log::log(format!(
                    "[Subtitles] Provider {} {}: {reason} after {:.3}s.",
                    method,
                    current.path(),
                    started.elapsed().as_secs_f64()
                ));
                Failure::new("retry", "Subtitle provider could not be reached.", 15)
            })?;
            if method == http::Method::GET && response.status().is_redirection() {
                let next = response
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|location| current.join(location).ok())
                    .filter(|next| {
                        next.origin() == origin
                            && next.path() == path
                            && next.username().is_empty()
                            && next.password().is_none()
                    })
                    .ok_or_else(|| {
                        Failure::new("retry", "Unrecognized subtitle provider redirect.", 300)
                    })?;

                current = next;
                continue;
            }
            final_response = Some(response);
            break;
        }
        let response = final_response
            .ok_or_else(|| Failure::new("retry", "Too many subtitle provider redirects.", 300))?;
        let status = response.status().as_u16();
        let retry: Option<u64> = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|s| s.min(MAX_RETRY_WAIT_SECS));
        let bytes = read_capped(response, 8 * 1024 * 1024).await?;
        let data: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if status == 401 || status == 403 {
            return Err(Failure::new(
                "configuration",
                "OpenSubtitles rejected the API key or account. Check Settings > Connections.",
                300,
            ));
        }
        if status == 406 || status == 402 || status == 429 {
            let quota = status != 429;
            let reset = data["reset_time_utc"]
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|d| {
                    (d.timestamp_millis().saturating_sub(now()).max(0) as u64 / 1000)
                        .min(MAX_RETRY_WAIT_SECS)
                });
            return Err(Failure::new(
                if quota { "quota" } else { "rate_limited" },
                if quota {
                    "OpenSubtitles download allowance reached; queued episodes will resume after reset."
                } else {
                    "Subtitle provider is rate limited. Retrying later."
                },
                reset
                    .unwrap_or(if quota { 86400 } else { retry.unwrap_or(300) })
                    .clamp(60, MAX_RETRY_WAIT_SECS),
            ));
        }
        if !(200..300).contains(&status) {
            return Err(Failure::new(
                "retry",
                "Subtitle provider returned an error.",
                if status >= 500 {
                    retry.unwrap_or(15).clamp(15, MAX_RETRY_WAIT_SECS)
                } else {
                    300
                },
            ));
        }
        if !data.is_object() {
            return Err(Failure::new(
                "retry",
                "Subtitle provider returned an unreadable response.",
                300,
            ));
        }
        Ok(data)
    }
    async fn bytes(&self, logical: &str) -> Result<Vec<u8>, Failure> {
        let mut logical = logical.to_string();
        for _ in 0..4 {
            let url = self.url(&logical)?;
            let client = self.client(url.clone()).await?;
            let request = client
                .get(url)
                .timeout(Duration::from_secs(25))
                .build()
                .map_err(|_| Failure::new("retry", "Invalid subtitle download request.", 300))?;
            let response = super::search::http::execute_with_handshake_retry(
                &client,
                request,
                Duration::from_secs(25),
            )
            .await
            .map_err(|_| Failure::new("retry", "Subtitle download failed.", 300))?;
            if response.status().is_redirection() {
                let next = response
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| url::Url::parse(&logical).ok()?.join(s).ok())
                    .ok_or_else(|| Failure::new("retry", "Invalid subtitle redirect.", 300))?;
                if next.scheme() != "https"
                    || !next.host_str().is_some_and(|h| {
                        h == "opensubtitles.com" || h.ends_with(".opensubtitles.com")
                    })
                    || !next.username().is_empty()
                    || next.password().is_some()
                {
                    return Err(Failure::new(
                        "retry",
                        "Unrecognized subtitle redirect.",
                        300,
                    ));
                }
                logical = next.into();
                continue;
            }
            if !response.status().is_success() {
                return Err(Failure::new(
                    "retry",
                    "Subtitle download is temporarily unavailable.",
                    300,
                ));
            }
            return read_capped(response, 4 * 1024 * 1024).await;
        }
        Err(Failure::new("retry", "Too many subtitle redirects.", 300))
    }
}

async fn read_capped(mut response: reqwest::Response, cap: usize) -> Result<Vec<u8>, Failure> {
    if response.content_length().is_some_and(|n| n > cap as u64) {
        return Err(Failure::new(
            "needs_review",
            "Subtitle response is too large.",
            0,
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Failure::new("retry", "Subtitle response was interrupted.", 15))?
    {
        if bytes.len() + chunk.len() > cap {
            return Err(Failure::new(
                "needs_review",
                "Subtitle response is too large.",
                0,
            ));
        }
        bytes.extend(chunk);
    }
    Ok(bytes)
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Video {
    ignored: bool,
    folder_lookup: bool,
    video_size: f64,
    id: String,
    parent: String,
    name: String,
    path: String,
    episode: Option<Episode>,
    state: String,
    detail: String,
    candidates: Vec<Candidate>,
    selected: Option<u64>,
    cache: String,
    sha1: String,
    size: usize,
    next: i64,
    attempts: u32,
    found: String,
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Save {
    revision: u64,
    manual: bool,
    inspect_only: bool,
    id: String,
    account: String,
    hash: String,
    parent: String,
    name: String,
    release: String,
    root_id: String,
    before_ids: Vec<String>,
    identity: Identity,
    state: String,
    detail: String,
    videos: Vec<Video>,
    next: i64,
    attempts: u32,
    missing_since: i64,
    wrap_new_file: bool,
    folder: Option<folders::Folder>,
    force: bool,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Store {
    version: u32,
    enabled: bool,
    off: bool,
    saves: Vec<Save>,
    provider_until: i64,
    provider_revision: String,
    provider_detail: String,
}
impl Default for Store {
    fn default() -> Self {
        Self {
            version: 1,
            enabled: true,
            off: false,
            saves: vec![],
            provider_until: 0,
            provider_revision: String::new(),
            provider_detail: String::new(),
        }
    }
}

struct Service {
    edits: tokio::sync::Mutex<()>,
    wake: tokio::sync::Notify,
    stop: CancellationToken,
    worker: Mutex<Option<crate::engine::runtime::JoinHandle<()>>>,
    http: Http,
}
fn service(engine: &Shared) -> Arc<Service> {
    let weak = Arc::downgrade(engine);
    engine.ext(move || Service {
        edits: tokio::sync::Mutex::new(()),
        wake: tokio::sync::Notify::new(),
        stop: CancellationToken::new(),
        worker: Mutex::new(None),
        http: Http {
            base: None,
            client_for: Arc::new(move |url| {
                let weak = weak.clone();
                Box::pin(async move {
                    weak.upgrade()
                        .ok_or("TBot is closing.")?
                        .net
                        .client_no_redirects(&url, None)
                        .await
                })
            }),
        },
    })
}
async fn load(engine: &Shared) -> Result<Store, String> {
    let Some(raw) = engine.db.get_setting(KEY).await? else {
        return Ok(Store::default());
    };
    let mut store: Store = serde_json::from_str(&raw)
        .map_err(|_| "The subtitle queue is unreadable; it was preserved.".to_string())?;
    if store.version != 1 {
        return Err("Unsupported subtitle queue version; it was preserved.".into());
    }

    store.enabled = true;

    for save in &mut store.saves {
        let mut kept = Vec::with_capacity(save.videos.len());
        for mut video in std::mem::take(&mut save.videos) {
            video.ignored = if video.folder_lookup {
                !(matching::movie_folder_media(
                    &video.name,
                    &video.path,
                    &save.name,
                    &save.identity,
                )? || matching::relevant_video(
                    &video.name,
                    &video.path,
                    &save.name,
                    &save.identity,
                    video.video_size,
                )?)
            } else {
                !matching::relevant_video(
                    &video.name,
                    &video.path,
                    &save.name,
                    &save.identity,
                    video.video_size,
                )?
            };

            if !video.ignored
                && video.state == "needs_review"
                && video.selected.is_none()
                && video.cache.is_empty()
                && ((!video.candidates.is_empty()
                    && video.detail
                        == "Choose a release match; automatic synchronization is uncertain.")
                    || video.detail == "Too many subtitle results. Refine the title identity.")
            {
                video.state = "queued".into();
                video.detail.clear();
                video.candidates.clear();
                video.next = 0;
            }
            if !video.ignored || ["verifying", "upload_unknown"].contains(&video.state.as_str()) {
                kept.push(video);
            }
        }
        select_main_feature(&save.name, &save.identity, &mut kept);
        save.videos = kept;
    }
    Ok(store)
}

fn select_main_feature(name: &str, identity: &Identity, videos: &mut Vec<Video>) {
    let kind = matching::media_type(name, identity);
    let movie = kind == "movie"
        || (kind.is_empty()
            && videos.iter().filter(|video| !video.ignored).all(|video| {
                video.episode.is_none()
                    && matches!(matching::episode(&video.name, &video.path), Ok(None))
            }));
    if !movie {
        return;
    }
    let Some(main) = videos
        .iter()
        .enumerate()
        .filter(|(_, video)| !video.ignored)
        .max_by(|(_, a), (_, b)| {
            b.folder_lookup
                .cmp(&a.folder_lookup)
                .then_with(|| a.video_size.total_cmp(&b.video_size))
                .then_with(|| b.path.cmp(&a.path))
        })
        .map(|(index, _)| index)
    else {
        return;
    };
    let mut index = 0;
    videos.retain_mut(|video| {
        let selected = index == main;
        index += 1;
        if selected {
            return true;
        }

        video.ignored = true;
        ["verifying", "upload_unknown"].contains(&video.state.as_str())
    });
}
async fn persist(engine: &Shared, store: &Store) -> Result<(), String> {
    engine
        .db
        .save_setting(
            KEY,
            &serde_json::to_string(store).map_err(|e| e.to_string())?,
        )
        .await
}
pub(crate) fn account(auth: &cloud::session::Auth) -> Result<String, String> {
    let uid = auth
        .cookies
        .cookies
        .get("UID")
        .and_then(Value::as_str)
        .and_then(|u| u.split('_').next())
        .filter(|u| !u.is_empty() && u.bytes().all(|b| b.is_ascii_digit()))
        .ok_or("115 account identity is unavailable.")?;
    Ok(digest(uid.as_bytes()))
}

pub async fn enqueue(
    cloud: &Arc<Cloud>,
    ctx: &Ctx,
    hash: &str,
    parent: &str,
    name: &str,
    before_ids: Vec<String>,
    identity: Option<&Value>,
    save_key: Option<&str>,
) -> Result<(), String> {
    let Some(engine) = cloud.engine.upgrade() else {
        return Ok(());
    };
    if switched_off(&engine).await {
        return Ok(());
    }
    let auth = cloud.read_latest(ctx).await.map_err(|e| e.message)?;
    let account = account(&auth)?;
    let svc = service(&engine);
    let _edit = svc.edits.lock().await;
    let mut store = load(&engine).await?;
    if store.off {
        return Ok(());
    }
    let mut prior_ids = before_ids.clone();
    prior_ids.sort();
    let prior = if hash.is_empty() {
        prior_ids.join(",")
    } else {
        String::new()
    };
    let id = digest(
        format!(
            "{account}\0{parent}\0{hash}\0{name}\0{prior}\0{}",
            save_key.unwrap_or("")
        )
        .as_bytes(),
    );
    if store.saves.iter().any(|s| s.id == id) {
        return Ok(());
    }
    if store.saves.len() >= MAX_JOBS {
        return Err("Subtitle queue is full. Existing jobs were preserved.".into());
    }

    if !hash.is_empty() {
        for old in &mut store.saves {
            if old.account == account
                && old.hash == hash
                && !terminal(&old.state)
                && old.videos.is_empty()
                && old
                    .folder
                    .as_ref()
                    .is_none_or(|folder| !folder.complete && !folder.in_flight())
            {
                old.state = "cancelled".into();
                old.detail = "Superseded by a newer save of this download.".into();
                old.next = i64::MAX;
                old.revision += 1;
            }
        }
    }
    store.saves.push(Save {
        id,
        account,
        hash: hash.into(),
        parent: parent.into(),
        name: name.into(),
        release: name.into(),
        before_ids,
        identity: Identity::from_value(identity),
        state: "waiting_video".into(),
        wrap_new_file: true,
        ..Default::default()
    });
    persist(&engine, &store).await?;
    svc.wake.notify_one();
    Ok(())
}

async fn read_switches(engine: &Shared) -> Result<(bool, bool), String> {
    #[derive(Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Flags {
        version: u32,
        off: bool,
    }
    impl Default for Flags {
        fn default() -> Self {
            Self {
                version: 1,
                off: false,
            }
        }
    }
    let Some(raw) = engine.db.get_setting(KEY).await? else {
        return Ok((true, false));
    };
    let flags: Flags = serde_json::from_str(&raw)
        .map_err(|_| "The subtitle queue is unreadable; it was preserved.".to_string())?;
    if flags.version != 1 {
        return Err("Unsupported subtitle queue version; it was preserved.".into());
    }
    Ok((true, flags.off))
}

async fn switched_off(engine: &Shared) -> bool {
    read_switches(engine).await.is_ok_and(|(_, off)| off)
}

pub fn start(engine: &Shared) {
    let svc = service(engine);
    let mut worker = svc.worker.lock();
    if worker.is_some() {
        return;
    }
    let weak = Arc::downgrade(engine);
    let owned = svc.clone();

    *worker = Some(crate::engine::runtime::spawn(async move {
        let provider = provider::Provider::default();
        loop {
            if owned.stop.is_cancelled() {
                break;
            }
            if let Some(engine) = weak.upgrade() {
                tokio::select! {
                    _=owned.stop.cancelled()=>break,
                    result=tick(&engine,&owned,&provider)=>{
                        match result {
                            Ok(true) => continue,
                            Ok(false) => {},
                            Err(_) => crate::log::log("[Subtitles] Could not update the local queue; it was preserved."),
                        }
                    }
                }
            } else {
                break;
            }
            tokio::select! {_=owned.stop.cancelled()=>break,_=owned.wake.notified()=>{},_=tokio::time::sleep(Duration::from_secs(2))=>{}}
        }
    }));
}

pub async fn downloads_completed(
    engine: &Shared,
    ctx: &Ctx,
    hashes: &HashSet<String>,
) -> Result<(), String> {
    if hashes.is_empty() || switched_off(engine).await {
        return Ok(());
    }
    let cloud = cloud::cloud(engine);
    let auth = cloud.read_latest(ctx).await.map_err(|e| e.message)?;
    let owner = account(&auth)?;
    let svc = service(engine);
    let _edit = svc.edits.lock().await;
    let mut store = load(engine).await?;
    if store.off {
        return Ok(());
    }
    let mut changed = false;
    for save in &mut store.saves {
        if save.account == owner
            && hashes.contains(&save.hash)
            && save.state == "waiting_video"
            && save.folder.is_none()
            && save.next > now()
        {
            save.next = 0;
            changed = true;
        }
    }
    if changed {
        persist(engine, &store).await?;
        svc.wake.notify_one();
    }
    Ok(())
}

pub(crate) async fn saved_poster_identity(
    engine: &Shared,
    root: &str,
    name: &str,
) -> Result<Option<(Identity, String)>, String> {
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Saved {
        account: String,
        root_id: String,
        name: String,
        identity: Identity,
    }
    #[derive(Deserialize)]
    struct Snapshot {
        version: u32,
        saves: Vec<Saved>,
    }
    let cloud = cloud::cloud(engine);
    let auth = cloud
        .read_latest(&Ctx::default())
        .await
        .map_err(|e| e.message)?;
    if !auth.ok() {
        return Ok(None);
    }
    let owner = account(&auth)?;
    let Some(raw) = engine.db.get_setting(KEY).await? else {
        return Ok(None);
    };
    let store: Snapshot = serde_json::from_str(&raw)
        .map_err(|_| "The saved title identities could not be read.".to_string())?;
    if store.version != 1 {
        return Err("Unsupported saved title identities.".into());
    }
    let mut found: Option<Identity> = None;
    for save in store
        .saves
        .into_iter()
        .filter(|save| save.account == owner && save.root_id == root && save.name == name)
    {
        let identity = save.identity;
        if !matches!(identity.media_type.as_str(), "movie" | "tv")
            || !identity
                .tmdb_id
                .is_some_and(|id| id > 0 && id < 10_000_000_000)
        {
            continue;
        }
        if found.as_ref().is_some_and(|old| {
            old.media_type != identity.media_type || old.tmdb_id != identity.tmdb_id
        }) {
            return Ok(None);
        }
        found = Some(identity);
    }
    if cloud.current_session().as_ref() != Some(&auth.session) {
        return Err("Cloud account changed.".into());
    }
    Ok(found.map(|identity| (identity, auth.session)))
}

pub async fn organized_download_root(
    engine: &Shared,
    ctx: &Ctx,
    hash: &str,
    parent: &str,
    file_id: &str,
) -> Result<Option<String>, String> {
    let cloud = cloud::cloud(engine);
    let auth = cloud.read_latest(ctx).await.map_err(|e| e.message)?;
    let owner = account(&auth)?;
    let store = load(engine).await?;
    let job = store.saves.iter().rev().find(|save| {
        save.account == owner
            && save.hash == hash
            && save.parent == parent
            && save
                .folder
                .as_ref()
                .is_some_and(|folder| folder.file_id() == file_id)
    });
    let Some(job) = job else { return Ok(None) };
    if !job.folder.as_ref().unwrap().complete || job.root_id.is_empty() {
        if terminal(&job.state) {
            return Ok(None);
        }
        return Err("The saved video is still being organized in 115. Wait for confirmation before saving again.".into());
    }
    Ok(Some(job.root_id.clone()))
}

pub async fn recycled_download_hashes(
    engine: &Shared,
    ctx: &Ctx,
    parent: &str,
    root_id: &str,
) -> Result<Vec<String>, String> {
    let auth = cloud::cloud(engine)
        .read_latest(ctx)
        .await
        .map_err(|e| e.message)?;
    let owner = account(&auth)?;
    let store = load(engine).await?;
    let jobs = store
        .saves
        .iter()
        .filter(|save| save.account == owner && save.parent == parent);
    if jobs.clone().any(|save| {
        !terminal(&save.state) && save.folder.as_ref().is_some_and(|folder| !folder.complete)
    }) {
        return Err("Folder organization is still being confirmed.".into());
    }
    Ok(jobs
        .filter(|save| save.root_id == root_id && !save.hash.is_empty())
        .map(|save| save.hash.clone())
        .collect())
}

pub async fn shutdown(engine: &Shared) {
    let svc = service(engine);
    svc.stop.cancel();
    let worker = svc.worker.lock().take();
    if let Some(worker) = worker {
        let _ = worker.await;
    }
}

async fn tick(
    engine: &Shared,
    svc: &Service,
    provider: &provider::Provider,
) -> Result<bool, String> {
    let initial = load(engine).await?;

    if initial.off || initial.saves.is_empty() {
        return Ok(false);
    }
    let cloud = cloud::cloud(engine);
    let auth = cloud
        .read_latest(&Ctx::default())
        .await
        .map_err(|e| e.message)?;
    if !auth.ok() {
        return Ok(false);
    }
    let owner = account(&auth)?;
    let ctx = Ctx {
        owner: Some(auth.session.clone()),
    };
    let (save, provider_until) = {
        let _lock = svc.edits.lock().await;
        let mut store = load(engine).await?;
        if store.off {
            return Ok(false);
        }
        let revision = digest(
            format!(
                "{}\0{}\0{}",
                credentials::value(engine, "opensubtitles", "apiKey"),
                credentials::value(engine, "opensubtitles", "username"),
                credentials::value(engine, "opensubtitles", "password")
            )
            .as_bytes(),
        );
        if store.provider_revision != revision {
            store.provider_revision = revision;
            store.provider_until = 0;
            store.provider_detail.clear();
            for s in &mut store.saves {
                for v in &mut s.videos {
                    if v.state == "configuration" || v.state == "quota" {
                        v.next = 0;
                    }
                }
            }
            persist(engine, &store).await?;
        }
        (
            store
                .saves
                .iter()
                .filter(|s| {
                    s.account == owner
                        && (store.enabled
                            || s.manual
                            || (s.wrap_new_file
                                && ["waiting_video", "retry"].contains(&s.state.as_str())))
                        && s.next <= now()
                        && (s.state == "waiting_video"
                            || s.state == "retry"
                            || (!s.inspect_only
                                && s.videos.iter().any(|v| {
                                    v.next <= now()
                                        && !terminal(&v.state)
                                        && (store.provider_until <= now()
                                            || v.state == "verifying"
                                            || v.state == "upload_unknown")
                                })))
                })
                .min_by_key(|s| (!s.manual, !s.inspect_only))
                .cloned(),
            store.provider_until,
        )
    };
    let Some(mut save) = save else {
        return Ok(false);
    };
    if save.state == "waiting_video" || save.state == "retry" {
        let prior_folder = save.folder.clone();
        match discover(engine, svc, &cloud, &ctx, &auth, &mut save).await {
            Ok(()) => {}
            Err(f) => {
                let advanced = f.state == "waiting_video"
                    && save.folder.as_ref().map(folders::Folder::progress)
                        != prior_folder.as_ref().map(folders::Folder::progress);
                apply_save_failure(&mut save, f);
                if advanced {
                    save.next = 0;
                }
            }
        }
        update(engine, svc, save).await?;
        return Ok(true);
    }
    let ready: Vec<usize> = save
        .videos
        .iter()
        .enumerate()
        .filter(|(_, v)| {
            v.next <= now()
                && !terminal(&v.state)
                && (provider_until <= now()
                    || v.state == "verifying"
                    || v.state == "upload_unknown")
        })
        .map(|(index, _)| index)
        .take(PARALLEL_VIDEOS)
        .collect();
    if ready.is_empty() {
        return Ok(false);
    }
    let (save, cloud, ctx, auth) = (&save, &cloud, &ctx, &auth);

    let results = futures::future::join_all(ready.into_iter().map(|index| async move {
        let mut video = save.videos[index].clone();
        let reconciling = video.state == "verifying" || video.state == "upload_unknown";
        let result = process(engine, svc, cloud, ctx, auth, save, &mut video, provider).await;
        (video, reconciling, result)
    }))
    .await;
    let mut global_until = 0;
    let mut global_detail = String::new();
    let mut finished = Vec::new();
    for (mut video, reconciling, result) in results {
        if let Err(f) = result {
            let seconds = retry_seconds(&f, video.attempts);
            let until = after_seconds(f.seconds);
            if (f.state == "quota" || f.state == "configuration" || f.state == "rate_limited")
                && until > global_until
            {
                global_until = until;
                global_detail = f.message.clone();
            }
            video.state = if reconciling && f.seconds > 0 {
                "upload_unknown".into()
            } else {
                f.state
            };
            video.detail = f.message;
            video.attempts += 1;
            video.next = if f.seconds == 0 {
                i64::MAX
            } else {
                after_seconds(seconds)
            };
        }
        finished.push(video);
    }
    let _lock = svc.edits.lock().await;
    let mut store = load(engine).await?;
    if global_until > 0 {
        store.provider_until = global_until;
        store.provider_detail = global_detail;
    }
    for video in &finished {
        store_video(&mut store, save, video);
    }
    persist(engine, &store).await?;
    Ok(true)
}
fn retry_seconds(failure: &Failure, prior_attempts: u32) -> u64 {
    if failure.state == "retry" && failure.seconds == 15 {
        (15 * (1u64 << prior_attempts.min(5))).min(300)
    } else {
        failure.seconds
    }
}
fn terminal(state: &str) -> bool {
    [
        "uploaded",
        "existing",
        "needs_review",
        "missing",
        "skipped",
        "cancelled",
        "absent",
    ]
    .contains(&state)
}
fn apply_save_failure(s: &mut Save, f: Failure) {
    s.state = f.state;
    s.detail = f.message;
    s.attempts += 1;
    s.next = if f.seconds == 0 {
        i64::MAX
    } else {
        after_seconds(f.seconds)
    };
}
fn mirror_inspection_progress(store: &mut Store, source: &Save, video: &Video) {
    for job in store.saves.iter_mut().filter(|job| {
        job.id != source.id
            && job.account == source.account
            && job.inspect_only
            && job.state == "inspected"
    }) {
        if let Some(target) = job.videos.iter_mut().find(|target| {
            target.id == video.id && target.parent == video.parent && target.name == video.name
        }) {
            let path = target.path.clone();
            *target = video.clone();
            target.path = path;
            target.next = i64::MAX;
        }
    }
}
async fn update(engine: &Shared, svc: &Service, save: Save) -> Result<(), String> {
    let _lock = svc.edits.lock().await;
    let mut store = load(engine).await?;
    let s = store
        .saves
        .iter_mut()
        .find(|s| s.id == save.id && s.revision == save.revision)
        .ok_or("Subtitle job changed while processing.")?;
    *s = save;
    persist(engine, &store).await
}
fn store_video(store: &mut Store, save: &Save, video: &Video) -> bool {
    let Some(target) = store
        .saves
        .iter_mut()
        .find(|s| s.id == save.id && s.revision == save.revision)
        .and_then(|s| s.videos.iter_mut().find(|v| v.id == video.id))
    else {
        return false;
    };
    *target = video.clone();
    mirror_inspection_progress(store, save, video);
    true
}

async fn discover(
    engine: &Shared,
    svc: &Service,
    cloud: &Arc<Cloud>,
    ctx: &Ctx,
    auth: &cloud::session::Auth,
    save: &mut Save,
) -> Result<(), Failure> {
    let started = std::time::Instant::now();
    still_allowed(engine, svc, save).await?;

    let mut task_item = String::new();
    if !save.hash.is_empty() {
        let tasks = cloud
            .fetch_offline_task_list(ctx, auth.header(), false)
            .await?;
        if let Some(task) = api::find_task_by_hash(&tasks, &save.hash) {
            if api::remote_failed(task) {
                return Err(Failure::new(
                    "cancelled",
                    "115 could not finish this download.",
                    0,
                ));
            }
            if !api::remote_done(task) {
                save.next = now() + 15_000;
                return Ok(());
            }
            let name = api::root_name(task);
            if !name.is_empty() && save.folder.is_none() {
                save.name = name;
            }
            let parent = task
                .get("wp_path_id")
                .map(|v| cloud::jsv::string(Some(v)))
                .unwrap_or_default();
            if !parent.is_empty() && save.folder.is_none() {
                save.parent = safety::id_str(&parent, false)?;
            }
            task_item = api::task_file_id(task);
        } else if save.root_id.is_empty() {
            return Err(Failure::new(
                "needs_review",
                "115 no longer lists this task. Check that the video finished before retrying.",
                0,
            ));
        }
    }
    still_allowed(engine, svc, save).await?;
    let rows = cloud
        .list_folder_items(ctx, auth.header(), &save.parent, None, Some(50))
        .await?;
    let normalized = rows
        .items
        .iter()
        .map(|row| safety::normalize_item(row, &save.parent))
        .collect::<Result<Vec<_>, _>>()?;
    let root = if save.folder.as_ref().is_some_and(|folder| !folder.complete) {
        folders::wrap(engine, svc, cloud, ctx, auth, save, None, &normalized).await?
    } else {
        let wanted = if save.root_id.is_empty() {
            task_item.as_str()
        } else {
            save.root_id.as_str()
        };
        let by_id: Vec<_> = normalized
            .iter()
            .filter(|item| !wanted.is_empty() && item.id == wanted)
            .cloned()
            .collect();
        let found = if by_id.len() == 1 || !save.root_id.is_empty() {
            Ok(by_id.into_iter().next())
        } else {
            api::match_item_by_name(&normalized, &save.name)
        };
        let root = match found {
            Ok(Some(root)) => {
                save.missing_since = 0;
                root
            }
            Ok(None) => {
                if save.missing_since == 0 {
                    save.missing_since = now();
                }
                let waited = now() - save.missing_since;
                if waited >= MISSING_GIVE_UP_MS {
                    return Err(Failure::new("needs_review", "115 finished this download, but it is no longer in its folder. It may have been deleted or moved.", 0));
                }
                let soon = !task_item.is_empty() && save.attempts < 3;
                let seconds = if soon {
                    5
                } else if waited < 10 * 60_000 {
                    30
                } else {
                    300
                };
                return Err(Failure::new(
                    "waiting_video",
                    "Waiting for the completed video to appear in 115.",
                    seconds,
                ));
            }
            Err(_) => {
                return Err(Failure::new(
                    "needs_review",
                    "More than one destination matches this save.",
                    0,
                ))
            }
        };
        if save.root_id.is_empty() {
            save.name = root.name.clone();
        }
        if save.before_ids.contains(&root.id) {
            return Err(Failure::new(
                "skipped",
                "This file existed before the save.",
                0,
            ));
        }
        save.root_id = root.id.clone();
        if save.wrap_new_file && !root.is_folder && matching::video(&root.name) {
            folders::wrap(engine, svc, cloud, ctx, auth, save, Some(root), &normalized).await?
        } else {
            root
        }
    };
    let main_folder = root.is_folder.then(|| root.name.clone());
    if save.folder.as_ref().is_none_or(|folder| folder.complete)
        && !root.name.is_empty()
        && save.name != root.name
    {
        if save.release.is_empty() || save.release == save.name {
            save.release = root.name.clone();
        }
        save.name = root.name.clone();
    }
    let mut files = Vec::new();
    let mut shipped = Vec::new();
    let mut siblings = std::collections::HashMap::new();
    siblings.insert(
        save.parent.clone(),
        rows.items
            .iter()
            .map(|row| safety::normalize_item(row, &save.parent))
            .collect::<Result<Vec<_>, _>>()?,
    );
    let mut stack = vec![(root, save.name.clone(), 0usize)];
    let mut visited = HashSet::new();
    while let Some((item, path, depth)) = stack.pop() {
        if !visited.insert(item.id.clone()) {
            return Err(Failure::new(
                "needs_review",
                "115 returned a repeated folder identity.",
                0,
            ));
        }
        if visited.len() > 20_000 || depth > 20 {
            return Err(Failure::new(
                "needs_review",
                "Saved folder exceeds the subtitle scan limit; no partial scan was accepted.",
                0,
            ));
        }
        if item.is_folder {
            still_allowed(engine, svc, save).await?;
            let listing = cloud
                .list_folder_items(ctx, auth.header(), &item.id, None, Some(50))
                .await?;
            siblings.insert(
                item.id.clone(),
                listing
                    .items
                    .iter()
                    .map(|row| safety::normalize_item(row, &item.id))
                    .collect::<Result<Vec<_>, _>>()?,
            );
            for row in listing.items {
                let child = safety::normalize_item(&row, &item.id)?;
                let child_path = format!("{path}/{}", child.name);
                stack.push((child, child_path, depth + 1));
            }
        } else {
            if let Some(subtitle) = matching::DownloadSubtitle::from_path(&path) {
                shipped.push(subtitle);
                continue;
            }
            let relevant =
                matching::relevant_video(&item.name, &path, &save.name, &save.identity, item.size)
                    .map_err(|e| Failure::new("needs_review", &e, 0))?;
            if !relevant
                && !(main_folder.is_some()
                    && matching::movie_folder_media(&item.name, &path, &save.name, &save.identity)
                        .map_err(|e| Failure::new("needs_review", &e, 0))?)
            {
                continue;
            }
            let identity = matching::inferred(&save.name, &save.identity);
            let ep = if identity.media_type == "movie" {
                Ok(None)
            } else {
                matching::episode(&item.name, &path)
            };
            let mut v = Video {
                folder_lookup: !relevant,
                video_size: item.size,
                id: item.id,
                parent: item.parent_cid,
                name: item.name,
                path,
                state: "queued".into(),
                ..Default::default()
            };
            match ep {
                Ok(ep) => {
                    v.episode = ep;
                    if v.episode.is_none() && identity.media_type == "tv" {
                        v.state = "needs_review".into();
                        v.detail = "Episode/season could not be identified safely.".into();
                    }
                }
                Err(e) => {
                    v.state = "needs_review".into();
                    v.detail = e;
                }
            }
            files.push(v);
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));

    let uploads: Vec<(String, String, usize, String)> = load(engine)
        .await
        .map_err(|_| Failure::new("retry", "Could not check subtitle upload progress.", 60))?
        .saves
        .iter()
        .filter(|job| job.account == save.account)
        .flat_map(|job| &job.videos)
        .chain(&save.videos)
        .filter(|video| video.state == "uploaded" && video.size > 0)
        .map(|video| {
            (
                video.id.clone(),
                video.parent.clone(),
                video.size,
                video.sha1.clone(),
            )
        })
        .collect();
    let movie = matching::media_type(&save.name, &save.identity) != "tv";
    for video in &mut files {
        if let Some(prior) = save.videos.iter().find(|prior| {
            prior.id == video.id
                && prior.parent == video.parent
                && prior.name == video.name
                && ["verifying", "upload_unknown"].contains(&prior.state.as_str())
        }) {
            let path = video.path.clone();
            *video = prior.clone();
            video.path = path;
            video.ignored = false;
            video.next = 0;
            continue;
        }
        let beside = siblings
            .get(&video.parent)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let target = matching::sidecar(&video.name).ok();
        let ours = beside.iter().find_map(|item| {
            if item.is_folder || Some(&item.name) != target.as_ref() {
                return None;
            }
            uploads
                .iter()
                .find(|(id, parent, size, _)| {
                    *id == video.id && *parent == video.parent && item.size == *size as f64
                })
                .map(|(_, _, size, sha1)| (*size, sha1.clone()))
        });
        let found = beside
            .iter()
            .find(|item| !item.is_folder && matching::existing_english(&video.name, &item.name))
            .map(|item| item.name.clone())
            .or_else(|| {
                shipped
                    .iter()
                    .find(|subtitle| subtitle.serves(video.episode.as_ref(), movie))
                    .map(|subtitle| subtitle.shown.clone())
            });
        if let Some((size, sha1)) = ours.filter(|_| video.state == "queued") {
            video.state = "uploaded".into();
            video.size = size;
            video.sha1 = sha1;
            video.detail = "English subtitles uploaded and verified.".into();
            video.next = i64::MAX;
        } else if let Some(found) = found.filter(|_| video.state == "queued") {
            video.found = found;

            if !save.force {
                video.state = "existing".into();
                video.detail = format!("English subtitle found in this download: {}.", video.found);
                video.next = i64::MAX;
            }
        } else if save.inspect_only && video.state == "queued" {
            video.state = "absent".into();
            video.detail = "No matching English subtitle file was found beside this video.".into();
            video.next = i64::MAX;
        }
    }
    select_main_feature(&save.name, &save.identity, &mut files);
    if files.is_empty() {
        return Err(Failure::new(
            "needs_review",
            "No relevant supported videos were found.",
            0,
        ));
    }
    if !save.inspect_only
        && files
            .iter()
            .any(|video| video.state == "queued" && video.episode.is_some())
    {
        still_allowed(engine, svc, save).await?;
        let mut identity = matching::inferred(&save.name, &save.identity);
        if identity.media_type.is_empty() {
            identity.media_type = matching::media_type(&save.name, &save.identity).into();
        }
        let episodes: Vec<Episode> = files
            .iter()
            .filter_map(|video| video.episode.clone())
            .collect();
        if let Some(found) = shows::fitting(engine, &identity, &episodes).await {
            crate::log::log(format!(
                "[Subtitles] {:?}: TMDB {} does not have every episode in this save; using {:?} ({}, TMDB {}).",
                identity.title,
                identity.tmdb_id.map_or("search".into(), |id| id.to_string()),
                found.title,
                found.year.map_or("no year".into(), |year| year.to_string()),
                found.tmdb_id.unwrap_or_default()
            ));
            save.identity = found;
        }
    }
    let queued = files.iter().filter(|video| video.state == "queued").count();
    let included = files.iter().filter(|video| !video.found.is_empty()).count();
    crate::log::log(format!("[Subtitles] {:?}: {queued} of {} videos to look up ({included} with English subtitles in the download{}), found in {:.1}s.",
        save.name, files.len(), if save.force { ", fetching anyway" } else { "" }, started.elapsed().as_secs_f64()));
    save.videos = files;
    save.state = if save.inspect_only {
        "inspected"
    } else {
        "processing"
    }
    .into();
    save.detail = String::new();
    save.next = 0;
    Ok(())
}

async fn still_allowed(engine: &Shared, svc: &Service, save: &Save) -> Result<(), Failure> {
    let (enabled, off) = {
        let _lock = svc.edits.lock().await;
        read_switches(engine)
            .await
            .map_err(|_| Failure::new("retry", "Could not read subtitle settings.", 60))?
    };
    if off {
        return Err(Failure::new(
            "retry",
            "English subtitles are turned off in Settings.",
            60,
        ));
    }
    if !enabled && !save.manual {
        return Err(Failure::new(
            "retry",
            "Automatic subtitle fetching is paused.",
            60,
        ));
    }
    Ok(())
}

async fn process(
    engine: &Shared,
    svc: &Service,
    cloud: &Arc<Cloud>,
    ctx: &Ctx,
    auth: &cloud::session::Auth,
    save: &Save,
    video: &mut Video,
    provider: &provider::Provider,
) -> Result<(), Failure> {
    let started = std::time::Instant::now();
    if !["verifying", "upload_unknown"].contains(&video.state.as_str()) {
        video.state = "processing".into();
        video.detail = "Looking up English subtitles.".into();
        checkpoint(engine, svc, save, video).await?;
    }
    let listing = cloud
        .list_folder_items(ctx, auth.header(), &video.parent, None, Some(50))
        .await?;
    let items = listing
        .items
        .iter()
        .map(|r| safety::normalize_item(r, &video.parent))
        .collect::<Result<Vec<_>, _>>()?;
    if !items
        .iter()
        .any(|i| i.id == video.id && i.name == video.name)
    {
        let message = if ["verifying", "upload_unknown"].contains(&video.state.as_str()) {
            "Video was moved, renamed, or removed before the upload could be verified."
        } else {
            "Video was moved, renamed, or removed. No subtitle was uploaded."
        };
        return Err(Failure::new("needs_review", message, 0));
    }
    let target = matching::sidecar(&video.name).map_err(|e| Failure::new("needs_review", &e, 0))?;

    if !["verifying", "upload_unknown"].contains(&video.state.as_str()) {
        let store = load(engine)
            .await
            .map_err(|_| Failure::new("retry", "Could not check subtitle upload progress.", 60))?;
        if let Some(prior) = store
            .saves
            .iter()
            .filter(|job| job.id != save.id && job.account == save.account)
            .flat_map(|job| &job.videos)
            .find(|prior| {
                prior.id == video.id
                    && prior.parent == video.parent
                    && ["verifying", "upload_unknown"].contains(&prior.state.as_str())
            })
        {
            video.state = "upload_unknown".into();
            video.size = prior.size;
            video.sha1 = prior.sha1.clone();
        }
    }
    if video.state == "verifying" || video.state == "upload_unknown" {
        if upload::verified(&listing.items, &target, video.size, &video.sha1) {
            video.state = "uploaded".into();
            video.detail = "English subtitles uploaded and verified.".into();
            video.next = i64::MAX;
            return Ok(());
        }
        video.state = "upload_unknown".into();
        video.detail="Upload outcome is unconfirmed. TBot will keep checking without uploading a second copy.".into();
        video.next = now() + 60_000;
        return Ok(());
    }

    if let Some(found) = items.iter().find(|i| {
        !i.is_folder
            && if save.force {
                i.name == target
            } else {
                matching::existing_english(&video.name, &i.name)
            }
    }) {
        video.state = "existing".into();
        video.found = found.name.clone();
        video.detail = if save.force {
            format!(
                "{} is already beside this video, so TBot kept it and fetched nothing.",
                found.name
            )
        } else {
            format!("English subtitle found in this download: {}.", found.name)
        };
        video.next = i64::MAX;
        return Ok(());
    }
    let id = matching::inferred(&save.name, &save.identity);
    if id.title.is_empty()
        || (video.episode.is_none() && id.media_type != "movie" && id.year.is_none())
    {
        return Err(Failure::new(
            "needs_review",
            "Title identity is incomplete; no subtitle was guessed.",
            0,
        ));
    }
    let account = provider::Account::read(engine);
    if video.cache.is_empty() {
        if video.selected.is_none() {
            video.candidates = provider
                .search_checked(
                    &svc.http,
                    &account,
                    &id,
                    video.episode.as_ref(),
                    if video.folder_lookup {
                        &save.name
                    } else {
                        &video.name
                    },
                    if video.folder_lookup || save.release.is_empty() {
                        &save.name
                    } else {
                        &save.release
                    },
                    now(),
                    || still_allowed(engine, svc, save),
                )
                .await?;
            if video.candidates.is_empty()
                && !video.folder_lookup
                && id.media_type == "movie"
                && video.episode.is_none()
                && !save.root_id.is_empty()
                && save.root_id != video.id
            {
                video.folder_lookup = true;
                video.candidates = provider
                    .search_checked(
                        &svc.http,
                        &account,
                        &id,
                        None,
                        &save.name,
                        &save.name,
                        now(),
                        || still_allowed(engine, svc, save),
                    )
                    .await?;
            }
            if video.candidates.is_empty() {
                return Err(Failure::new(
                    "no_match",
                    "No matching English subtitle is available yet. Retrying tomorrow.",
                    86400,
                ));
            }
            video.selected = matching::automatic(&video.candidates);

            checkpoint(engine, svc, save, video).await?;
        }
        let found = started.elapsed().as_secs_f64();

        still_allowed(engine, svc, save).await?;
        let text = provider
            .download(&svc.http, &account, video.selected.unwrap(), now())
            .await?;
        let cache = digest(text.as_bytes());
        let size = text.len();
        let sha1 = hex::encode(sha1::Sha1::digest(text.as_bytes()));
        let dir = engine.paths.engine.join("subtitles");
        cache_subtitle(dir, cache.clone(), text).await?;
        video.cache = cache;
        video.size = size;
        video.sha1 = sha1;
        checkpoint(engine, svc, save, video).await?;
        crate::log::log(format!(
            "[Subtitles] {:?}: chosen in {found:.1}s, downloaded in {:.1}s.",
            video.name,
            started.elapsed().as_secs_f64() - found
        ));
    }
    let uploading = std::time::Instant::now();
    if video.cache.len() != 64 || !video.cache.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Failure::new(
            "needs_review",
            "Invalid subtitle cache identity.",
            0,
        ));
    }
    let bytes = tokio::fs::read(
        engine
            .paths
            .engine
            .join("subtitles")
            .join(format!("{}.srt", video.cache)),
    )
    .await
    .map_err(|_| {
        Failure::new(
            "needs_review",
            "Cached subtitle is missing. Retry to download it again.",
            0,
        )
    })?;
    if digest(&bytes) != video.cache {
        return Err(Failure::new(
            "needs_review",
            "Cached subtitle failed its checksum.",
            0,
        ));
    }
    if svc.stop.is_cancelled() {
        return Err(Failure::new(
            "retry",
            "TBot is closing; work will resume next time.",
            60,
        ));
    }

    still_allowed(engine, svc, save).await?;

    let prepared = upload::prepare(
        cloud,
        ctx,
        auth,
        &svc.http,
        save.force,
        &video.parent,
        &video.id,
        &video.name,
        &target,
        &bytes,
    )
    .await?;
    {
        let _lock = svc.edits.lock().await;
        if svc.stop.is_cancelled() {
            return Err(Failure::new(
                "retry",
                "TBot is closing; work will resume next time.",
                60,
            ));
        }
        cloud.key(ctx, auth.header())?;
        let mut store = load(engine).await.map_err(|_| {
            Failure::new(
                "retry",
                "Could not persist subtitle progress. Upload was not started.",
                60,
            )
        })?;
        if store.off || (!store.enabled && !save.manual) {
            return Err(Failure::new(
                "retry",
                "Subtitle upload paused before dispatch.",
                60,
            ));
        }
        let mut pending = video.clone();
        pending.state = "verifying".into();
        pending.detail = "Uploading English subtitles.".into();
        pending.next = now() + 5000;
        if !store_video(&mut store, save, &pending) {
            return Err(Failure::new(
                "retry",
                "Subtitle job changed before upload. Upload was not started.",
                60,
            ));
        }
        persist(engine, &store).await.map_err(|_| {
            Failure::new(
                "retry",
                "Could not persist subtitle progress. Upload was not started.",
                60,
            )
        })?;
        *video = pending;
    }
    upload::dispatch(cloud, ctx, auth, prepared).await?;
    crate::log::log(format!(
        "[Subtitles] {:?}: uploaded in {:.1}s.",
        video.name,
        uploading.elapsed().as_secs_f64()
    ));

    video.next = 0;
    Ok(())
}
async fn checkpoint(
    engine: &Shared,
    svc: &Service,
    save: &Save,
    video: &Video,
) -> Result<(), Failure> {
    let failed = || {
        Failure::new(
            "retry",
            "Could not persist subtitle progress. Upload was not started.",
            60,
        )
    };
    let _lock = svc.edits.lock().await;
    let mut store = load(engine).await.map_err(|_| failed())?;
    if !store_video(&mut store, save, video) {
        return Err(failed());
    }
    persist(engine, &store).await.map_err(|_| failed())
}

pub async fn validate_account(
    engine: &Shared,
    values: &serde_json::Map<String, Value>,
) -> Result<(), String> {
    let get = |key| {
        values
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let account = provider::Account {
        api_key: get("apiKey"),
        username: get("username"),
        password: get("password"),
    };
    provider::Provider::default()
        .verify(&service(engine).http, &account, now())
        .await
        .map_err(|e| e.message)
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(
            "/api/subtitles/settings",
            get(settings_get).post(settings_post),
        )
        .route("/api/115/subtitles", get(status_get).post(retry_post))
        .route("/api/115/subtitles/title", axum::routing::post(title_post))
}
async fn settings_get(State(engine): State<Shared>) -> Response {
    match load(&engine).await{Ok(s)=>Json(json!({"enabled":s.enabled,"on":!s.off,"configured":!credentials::value(&engine,"opensubtitles","apiKey").is_empty()})).into_response(),Err(e)=>super::json_error(StatusCode::INTERNAL_SERVER_ERROR,&e)}
}

async fn settings_post(State(engine): State<Shared>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let on = body["on"].as_bool();
    if on.is_none() && body["enabled"].as_bool().is_none() {
        return super::json_error(StatusCode::BAD_REQUEST, "on must be a boolean.");
    }
    let svc = service(&engine);
    let _lock = svc.edits.lock().await;
    let result = async {
        let mut s = load(&engine).await?;
        s.enabled = true;
        if let Some(on) = on {
            s.off = !on;
        }
        persist(&engine, &s).await?;
        Ok::<bool, String>(!s.off)
    }
    .await;
    match result {
        Ok(on) => {
            svc.wake.notify_one();
            Json(json!({"enabled":true,"on":on})).into_response()
        }
        Err(e) => super::json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}
fn off_response() -> Response {
    super::json_error(
        StatusCode::CONFLICT,
        "English subtitles are turned off in Settings.",
    )
}
async fn status_get(State(engine): State<Shared>) -> Response {
    if switched_off(&engine).await {
        return Json(json!({"enabled":true,"on":false,"jobs":[]})).into_response();
    }
    let cloud = cloud::cloud(&engine);
    let auth = match cloud.read_latest(&Ctx::default()).await {
        Ok(a) if a.ok() => a,
        _ => return super::json_error(StatusCode::UNAUTHORIZED, "Sign in to 115."),
    };
    let owner = match account(&auth) {
        Ok(o) => o,
        Err(e) => return super::json_error(StatusCode::CONFLICT, &e),
    };
    match load(&engine).await {
        Ok(s) => {
            if s.off {
                return Json(json!({"enabled":true,"on":false,"jobs":[]})).into_response();
            }
            let provider_paused = s.provider_until > now();
            let provider_detail = provider_paused.then(|| {
                if s.provider_detail.is_empty() {
                    "Subtitle provider is paused; queued episodes will resume automatically."
                } else {
                    s.provider_detail.as_str()
                }
            });
            let jobs:Vec<_>=s.saves.iter().filter(|s|s.account==owner).map(|s|json!({"id":s.id,"hash":s.hash,"rootId":s.root_id,"parentId":s.parent,"manual":s.manual,"inspectOnly":s.inspect_only,"name":s.name,"mediaType":matching::media_type(&s.name,&s.identity),"state":s.state,"detail":s.detail,"providerPaused":provider_paused,"providerDetail":provider_detail,"wrappedFileId":s.folder.as_ref().filter(|folder|folder.complete).map(|folder|folder.file_id()),"videos":s.videos.iter().filter(|v| !v.ignored).map(|v|json!({"id":v.id,"parentId":v.parent,"name":v.name,"path":v.path,"episode":v.episode,"state":v.state,"detail":v.detail,"found":v.found,"candidates":v.candidates})).collect::<Vec<_>>()})).collect();
            if cloud.current_session().as_ref() != Some(&auth.session) {
                return super::json_error(StatusCode::CONFLICT, "Cloud account changed.");
            }
            Json(json!({"enabled":s.enabled,"on":true,"jobs":jobs,"session":auth.session}))
                .into_response()
        }
        Err(e) => super::json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

async fn title_post(State(engine): State<Shared>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let action = body["action"].as_str().unwrap_or("");

    if !["inspect", "fetch", "force"].contains(&action) {
        return super::json_error(StatusCode::BAD_REQUEST, "Invalid subtitle action.");
    }
    if switched_off(&engine).await {
        return off_response();
    }
    let cloud = cloud::cloud(&engine);
    let auth = match cloud.read_latest(&Ctx::default()).await {
        Ok(auth) if auth.ok() => auth,
        _ => return super::json_error(StatusCode::UNAUTHORIZED, "Sign in to 115."),
    };
    if body["cloudSession"].as_str() != Some(&auth.session) {
        return super::json_error(
            StatusCode::CONFLICT,
            "Cloud account changed. Refresh Cloud.",
        );
    }
    let ctx = Ctx {
        owner: Some(auth.session.clone()),
    };
    let result: Result<String, (StatusCode, String)> = async {
        let bad = |message: String| (StatusCode::BAD_REQUEST, message);
        let owner = account(&auth).map_err(bad)?;
        let item_id = safety::id(body.get("itemId"), false).map_err(|e| bad(e.message))?;
        let parent = safety::id(body.get("parentId"), true).map_err(|e| bad(e.message))?;
        let listing = cloud
            .list_folder_items(&ctx, auth.header(), &parent, None, Some(50))
            .await
            .map_err(|e| bad(e.message))?;
        let items = listing
            .items
            .iter()
            .map(|row| safety::normalize_item(row, &parent))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| bad(e.message))?;
        let matches: Vec<_> = items.iter().filter(|item| item.id == item_id).collect();
        if matches.len() != 1 {
            return Err(bad(
                "This title is no longer in that 115 folder. Refresh Cloud.".into(),
            ));
        }
        let item = matches[0];
        let svc = service(&engine);
        let _lock = svc.edits.lock().await;
        cloud.key(&ctx, auth.header()).map_err(|e| bad(e.message))?;
        let mut store = load(&engine).await.map_err(bad)?;
        if store.off {
            return Err((
                StatusCode::CONFLICT,
                "English subtitles are turned off in Settings.".into(),
            ));
        }

        let tracked = if action != "inspect" {
            store
                .saves
                .iter()
                .rev()
                .find(|job| {
                    job.account == owner
                        && job.parent == parent
                        && job.wrap_new_file
                        && job.state != "cancelled"
                        && (job.root_id == item_id
                            || (job.root_id.is_empty()
                                && !item.is_folder
                                && !terminal(&job.state)
                                && !job.before_ids.contains(&item_id)
                                && api::match_item_by_name(std::slice::from_ref(item), &job.name)
                                    .is_ok_and(|found| found.is_some())))
                })
                .map(|job| job.id.clone())
        } else {
            None
        };
        let id = tracked.unwrap_or_else(|| {
            digest(format!("manual\0{owner}\0{parent}\0{item_id}\0{}", item.is_folder).as_bytes())
        });
        if !store.saves.iter().any(|job| job.id == id) {
            if store.saves.len() >= MAX_JOBS {
                return Err(bad(
                    "Subtitle queue is full. Existing jobs were preserved.".into()
                ));
            }
            let prior = store
                .saves
                .iter()
                .find(|job| job.account == owner && job.root_id == item_id && job.parent == parent);
            let prior_renamed = prior.is_some_and(|job| job.name != item.name);
            let identity = prior
                .filter(|job| !prior_renamed || job.identity.tmdb_id.is_some())
                .map(|job| job.identity.clone())
                .unwrap_or_else(|| Identity::from_value(body.get("identity")));
            let release = prior
                .filter(|job| {
                    !prior_renamed || (!job.release.is_empty() && job.release != job.name)
                })
                .map(|job| job.release.clone())
                .unwrap_or_else(|| item.name.clone());
            store.saves.push(Save {
                id: id.clone(),
                account: owner,
                root_id: item_id,
                parent,
                name: item.name.clone(),
                release,
                identity,
                manual: true,
                inspect_only: action == "inspect",
                state: "waiting_video".into(),
                ..Default::default()
            });
        }
        let job = store.saves.iter_mut().find(|job| job.id == id).unwrap();
        if job.folder.as_ref().is_none_or(|folder| folder.complete) {
            if job.name != item.name {
                if job.release.is_empty() || job.release == job.name {
                    job.release = item.name.clone();
                }
                if job.identity.tmdb_id.is_none() {
                    job.identity = Identity::from_value(body.get("identity"));
                }
                job.name = item.name.clone();
            } else if job.identity.tmdb_id.is_none() && job.identity.title.is_empty() {
                let supplied = Identity::from_value(body.get("identity"));
                if supplied.tmdb_id.is_some() || !supplied.title.is_empty() {
                    job.identity = supplied;
                }
            }
        } else if let Some(folder) = job.folder.as_mut() {
            folder.reset_wait();
        }
        if action != "inspect" {
            job.manual = true;
            job.inspect_only = false;
            job.force = action == "force";
            job.revision += 1;
            job.next = 0;
            job.detail.clear();
            job.missing_since = 0;

            job.state = "waiting_video".into();
        } else if job.inspect_only
            || (!job.videos.is_empty()
                && job.videos.iter().all(|video| {
                    ["uploaded", "existing", "absent", "skipped"].contains(&video.state.as_str())
                }))
        {
            job.inspect_only = true;
            job.state = "waiting_video".into();
            job.next = 0;
            job.revision += 1;
        }
        persist(&engine, &store).await.map_err(bad)?;
        svc.wake.notify_one();
        Ok(id)
    }
    .await;
    match result {
        Ok(id) => Json(json!({"success":true,"jobId":id,"session":auth.session})).into_response(),
        Err((status, message)) => super::json_error(status, &message),
    }
}
async fn retry_post(State(engine): State<Shared>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if switched_off(&engine).await {
        return off_response();
    }
    let cloud = cloud::cloud(&engine);
    let auth = match cloud.read_latest(&Ctx::default()).await {
        Ok(a) if a.ok() => a,
        _ => return super::json_error(StatusCode::UNAUTHORIZED, "Sign in to 115."),
    };
    if body["cloudSession"].as_str() != Some(&auth.session) {
        return super::json_error(
            StatusCode::CONFLICT,
            "Cloud account changed. Refresh Cloud.",
        );
    }
    let owner = match account(&auth) {
        Ok(o) => o,
        Err(e) => return super::json_error(StatusCode::CONFLICT, &e),
    };
    let svc = service(&engine);
    let _lock = svc.edits.lock().await;
    let result: Result<(), (StatusCode, String)> = async {
        let bad = |message: String| (StatusCode::BAD_REQUEST, message);
        let mut store = load(&engine).await.map_err(bad)?;
        if store.off {
            return Err((
                StatusCode::CONFLICT,
                "English subtitles are turned off in Settings.".into(),
            ));
        }
        let save = store
            .saves
            .iter_mut()
            .find(|s| s.account == owner && Some(s.id.as_str()) == body["jobId"].as_str())
            .ok_or_else(|| bad("Subtitle job not found.".into()))?;
        save.inspect_only = false;
        if let Some(video_id) = body["videoId"].as_str() {
            let v = save
                .videos
                .iter_mut()
                .find(|v| v.id == video_id)
                .ok_or_else(|| bad("Episode not found.".into()))?;
            if ["uploaded", "existing", "verifying", "upload_unknown"].contains(&v.state.as_str()) {
                return Err(bad(
                    "This upload is complete or awaiting verification; it cannot be repeated."
                        .into(),
                ));
            }
            if let Some(id) = body["fileId"].as_u64() {
                if !v.candidates.iter().any(|c| c.file_id == id) {
                    return Err(bad("Subtitle candidate is no longer available.".into()));
                }
                v.selected = Some(id);
            } else {
                v.selected = None;
            }
            v.cache.clear();
            v.sha1.clear();
            v.size = 0;
            v.next = 0;
            v.state = "queued".into();
            v.detail = String::new();
            save.next = 0;
        } else {
            if !save.videos.is_empty() {
                return Err(bad("Retry an individual episode.".into()));
            }
            save.next = 0;
            save.missing_since = 0;
            if let Some(folder) = save.folder.as_mut() {
                folder.reset_wait();
            }
            save.state = "waiting_video".into();
        }
        save.revision += 1;
        persist(&engine, &store).await.map_err(bad)
    }
    .await;
    match result {
        Ok(()) => {
            svc.wake.notify_one();
            Json(json!({"success":true})).into_response()
        }
        Err((status, e)) => super::json_error(status, &e),
    }
}
