use super::http::{form, Req, BROWSER_UA};
use super::safety::{self, fail, Item};
use super::{jsv, Cloud, CloudError, Ctx};
use crate::engine::search::util::encode_uri_component;
use futures::FutureExt;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

pub const YUN_DOWNLOADS_FOLDER: &str = "\u{4e91}\u{4e0b}\u{8f7d}";
pub const LEGACY_YUN_DOWNLOADS_FOLDER: &str =
    "\u{00e4}\u{00ba}\u{2018}\u{00e4}\u{00b8}\u{2039}\u{00e8}\u{00bd}\u{00bd}";

#[derive(Clone, Debug, Default)]
pub struct Sign {
    pub at: i64,
    pub sign: Value,
    pub time: Value,
    pub account: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Tracked {
    pub seq: u64,
    pub owner: String,
    pub operation_id: String,
    pub hash: String,
    pub name: Value,
    pub percent: f64,
    pub status: String,
    pub done: bool,
    pub failed: bool,
    pub task_file_id: Option<String>,
    pub delete_file_id: Option<String>,
    pub root_id: Option<String>,
    pub root_name: Value,
    pub cloud_ready: bool,
    pub cloud_missing: bool,
    pub cloud_error: String,
    pub parent_cid: Value,
    pub added_at: i64,
    pub finished_at: i64,
    pub cancel_pending: bool,
    pub absent_listings: u8,
}

const FOLDER_MISS_TTL: i64 = 10 * 60 * 1000;
const SIGN_TIMEOUT_TTL: i64 = 30 * 1000;
const VANISHED_AFTER: i64 = 5 * 60 * 1000;

#[derive(Default)]
pub struct State {
    pub folder_cid_cache: HashMap<String, String>,
    pub folder_misses: HashMap<String, i64>,
    pub sign_timeout: Option<(String, i64, CloudError)>,
    pub offline_tasks: HashMap<String, Tracked>,
    pub task_order: Vec<String>,
    pub offline_backoff_until: i64,
    pub offline_sign: Sign,
    pub task_list_cache: (i64, Option<Arc<Vec<Value>>>, Option<String>),
    pub poller: u64,
    pub poller_running: bool,
    pub account_generation: u64,
    pub refresh_running: Option<String>,
    pub seq: u64,
    pub progress_seen: HashMap<String, (f64, i64)>,
    pub uncertain_shares: HashMap<String, i64>,
}

impl State {
    pub fn insert_task(&mut self, mut task: Tracked) {
        self.seq += 1;
        task.seq = self.seq;
        if !self.offline_tasks.contains_key(&task.hash) {
            self.task_order.push(task.hash.clone());
        }
        self.offline_tasks.insert(task.hash.clone(), task);
    }
    pub fn remove_task(&mut self, hash: &str) {
        self.offline_tasks.remove(hash);
        self.task_order.retain(|h| h != hash);
    }
    pub fn prune_foreign_tasks(&mut self, owner: Option<&String>) {
        let Some(owner) = owner else {
            self.clear_tasks();
            return;
        };
        let foreign: Vec<String> = self
            .offline_tasks
            .values()
            .filter(|t| &t.owner != owner)
            .map(|t| t.hash.clone())
            .collect();
        for hash in foreign {
            self.remove_task(&hash);
        }
    }
    pub fn expire_terminal(&mut self, now: i64) {
        let mut expired = Vec::new();
        for (hash, t) in self.offline_tasks.iter_mut() {
            if t.done || t.failed {
                if t.finished_at == 0 {
                    t.finished_at = now;
                }
                if !t.cancel_pending && now - t.finished_at > 60000 {
                    expired.push(hash.clone());
                }
            }
        }
        for hash in expired {
            self.remove_task(&hash);
        }
    }
    pub fn needs_polling(&self) -> bool {
        self.needs_polling_for(None)
    }
    pub fn needs_polling_for(&self, owner: Option<&String>) -> bool {
        self.offline_tasks.values().any(|t| {
            owner.is_none_or(|o| &t.owner == o)
                && (t.cancel_pending
                    || (!t.done && !t.failed)
                    || (t.done && !t.failed && !(t.cloud_ready && t.root_id.is_some())))
        })
    }
    pub fn drop_finished_cancellations(
        &mut self,
        listed: &std::collections::HashSet<String>,
        owner: Option<&String>,
    ) {
        let gone: Vec<String> = self
            .offline_tasks
            .values()
            .filter(|t| t.cancel_pending && Some(&t.owner) == owner && !listed.contains(&t.hash))
            .map(|t| t.hash.clone())
            .collect();
        for hash in gone {
            self.remove_task(&hash);
        }
    }
    pub fn drop_vanished_downloads(
        &mut self,
        listed: &std::collections::HashSet<String>,
        owner: Option<&String>,
        now: i64,
    ) {
        let mut gone = Vec::new();
        for t in self.offline_tasks.values_mut() {
            if t.cancel_pending || t.done || t.failed || Some(&t.owner) != owner {
                continue;
            }
            if listed.contains(&t.hash) {
                t.absent_listings = 0;
                continue;
            }
            t.absent_listings = t.absent_listings.saturating_add(1);
            if t.absent_listings >= 2 && now - t.added_at > VANISHED_AFTER {
                gone.push(t.hash.clone());
            }
        }
        for hash in gone {
            self.remove_task(&hash);
        }
    }
    pub fn clear_tasks(&mut self) {
        self.offline_tasks.clear();
        self.task_order.clear();
    }
}

pub struct Listed {
    pub items: Vec<Value>,
}

impl Cloud {
    pub(super) fn reset_account_state(&self) {
        let mut s = self.state.lock();

        s.poller += 1;
        s.poller_running = false;
        s.account_generation = s.account_generation.wrapping_add(1);
        s.folder_cid_cache.clear();
        s.folder_misses.clear();
        s.sign_timeout = None;
        s.clear_tasks();
        s.offline_sign = Sign::default();
        s.task_list_cache = (0, None, None);
        s.progress_seen.clear();
        s.uncertain_shares.clear();
    }

    pub fn insert_tracked_task(
        &self,
        ctx: &Ctx,
        cookie: &str,
        task: Tracked,
    ) -> Result<(), CloudError> {
        let generation = self.state.lock().account_generation;
        self.key(ctx, cookie)?;
        let mut s = self.state.lock();
        if s.account_generation != generation {
            return Err(CloudError::changed(
                "Cloud account changed. Refresh Cloud before continuing.",
            ));
        }
        s.insert_task(task);
        Ok(())
    }

    pub fn clear_task_list_cache(&self) {
        self.state.lock().task_list_cache = (0, None, None);
    }

    pub fn offline_backoff_until(&self) -> i64 {
        self.state.lock().offline_backoff_until
    }

    async fn pause(&self, ms: u64) {
        if self.setup.pacing {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
    }

    pub fn headers(
        &self,
        ctx: &Ctx,
        cookie: &str,
        form: bool,
    ) -> Result<Vec<(String, String)>, CloudError> {
        self.key(ctx, cookie)?;
        let mut h = vec![
            ("User-Agent".to_string(), BROWSER_UA.to_string()),
            ("Cookie".into(), cookie.to_string()),
            ("Referer".into(), "https://115.com/".into()),
            ("Accept".into(), "application/json, text/plain, */*".into()),
        ];
        if form {
            h.push((
                "Content-Type".into(),
                "application/x-www-form-urlencoded".into(),
            ));
        }
        Ok(h)
    }

    pub fn may_be_stale_folder(e: &CloudError) -> bool {
        !e.rate_limited()
            && !e.is_cooldown()
            && !e.timed_out()
            && e.code != Some(super::session::CHANGED_CODE)
            && !matches!(e.status, Some(401 | 409 | 413))
            && !matches!(e.response, Some(401 | 403))
    }

    fn normalize_folder_name<'a>(name: &'a str) -> &'a str {
        if name == LEGACY_YUN_DOWNLOADS_FOLDER {
            YUN_DOWNLOADS_FOLDER
        } else {
            name
        }
    }

    pub fn cached_folder_cid(&self, ctx: &Ctx, cookie: &str, name: &str) -> Option<String> {
        let account = self.key(ctx, cookie).ok()?;
        let key = format!("{account}:{name}");
        self.state.lock().folder_cid_cache.get(&key).cloned()
    }

    pub fn invalidate_folder_cid(
        &self,
        ctx: &Ctx,
        cookie: &str,
        name: &str,
        expected: Option<&str>,
    ) {
        let Ok(account) = self.key(ctx, cookie) else {
            return;
        };
        let key = format!("{account}:{name}");
        let mut s = self.state.lock();
        if expected.is_none_or(|cid| s.folder_cid_cache.get(&key).map(String::as_str) == Some(cid))
        {
            s.folder_cid_cache.remove(&key);
        }
        s.folder_misses.remove(&key);
    }

    pub fn invalidate_downloads_folders(&self, ctx: &Ctx, cookie: &str) {
        self.invalidate_folder_cid(ctx, cookie, YUN_DOWNLOADS_FOLDER, None);
        self.invalidate_folder_cid(ctx, cookie, LEGACY_YUN_DOWNLOADS_FOLDER, None);
    }

    pub async fn resolve_and_list_folder(
        self: &Arc<Self>,
        ctx: &Ctx,
        cookie: &str,
        name: &str,
        limit: Option<i64>,
        max_pages: Option<i64>,
    ) -> Result<(String, Listed), CloudError> {
        let normalized = Self::normalize_folder_name(name);
        let was_cached = self.cached_folder_cid(ctx, cookie, normalized).is_some();
        let cid = self.get_folder_cid(ctx, cookie, name).await?;
        match self
            .list_folder_items(ctx, cookie, &cid, limit, max_pages)
            .await
        {
            Ok(listed) => Ok((cid, listed)),
            Err(err) if was_cached && Self::may_be_stale_folder(&err) => {
                self.invalidate_folder_cid(ctx, cookie, normalized, Some(&cid));
                let fresh_cid = self.get_folder_cid(ctx, cookie, name).await?;
                if fresh_cid == cid {
                    return Err(err);
                }
                let listed = self
                    .list_folder_items(ctx, cookie, &fresh_cid, limit, max_pages)
                    .await?;
                Ok((fresh_cid, listed))
            }
            Err(err) => Err(err),
        }
    }

    pub(super) async fn list_existing_downloads(
        &self,
        ctx: &Ctx,
        cookie: &str,
    ) -> Result<(String, Listed), CloudError> {
        let Some(cid) = self
            .find_downloads_folder(ctx, cookie, YUN_DOWNLOADS_FOLDER)
            .await?
        else {
            return Ok((String::new(), Listed { items: Vec::new() }));
        };
        match self.list_folder_items(ctx, cookie, &cid, None, None).await {
            Ok(items) => Ok((cid, items)),
            Err(error) => {
                if Self::may_be_stale_folder(&error) {
                    self.invalidate_folder_cid(ctx, cookie, YUN_DOWNLOADS_FOLDER, Some(&cid));
                }
                Err(error)
            }
        }
    }

    pub async fn get_folder_cid(
        self: &Arc<Self>,
        ctx: &Ctx,
        cookie: &str,
        name: &str,
    ) -> Result<String, CloudError> {
        let name = Self::normalize_folder_name(name);
        let account = self.key(ctx, cookie)?;
        let key = format!("{account}:{name}");
        let shared = {
            let mut folders = self.folders.lock();
            if let Some(existing) = folders.get(&key) {
                existing.clone()
            } else {
                let (me, ctx, cookie, name, k) = (
                    self.clone(),
                    ctx.clone(),
                    cookie.to_string(),
                    name.to_string(),
                    key.clone(),
                );
                let work = async move {
                    let result = me.create_folder(&ctx, &cookie, &name, &k).await;
                    me.folders.lock().remove(&k);
                    result
                }
                .boxed()
                .shared();
                folders.insert(key.clone(), work.clone());
                work
            }
        };
        shared.await
    }

    async fn create_folder(
        &self,
        ctx: &Ctx,
        cookie: &str,
        name: &str,
        key: &str,
    ) -> Result<String, CloudError> {
        if let Some(found) = self.find_folder_cid_exact(ctx, cookie, name).await? {
            return Ok(found);
        }
        let attempt = async {
            let r = self
                .send(
                    ctx,
                    Req::post(
                        "https://webapi.115.com/files/add",
                        form(&[("pid", "0".into()), ("cname", name.into())]),
                        12000,
                    )
                    .headers(self.headers(ctx, cookie, true)?),
                )
                .await?;
            if !safety::successful(&r.data) {
                return Err(fail("115 rejected folder creation.", 502));
            }
            let d = &r.data;
            let nested = d.get("data");
            let raw = jsv::first_truthy(&[
                d.get("cid"),
                d.get("file_id"),
                nested.and_then(|n| n.get("cid")),
                nested.and_then(|n| n.get("file_id")),
            ])
            .or_else(|| nested.and_then(|n| n.get("file_id")));
            let cid = safety::id(raw, false)?;
            self.state
                .lock()
                .folder_cid_cache
                .insert(key.to_string(), cid.clone());
            Ok(cid)
        };
        match attempt.await {
            Ok(cid) => Ok(cid),
            Err(error) => {
                if let Some(reconciled) = self.find_folder_cid_exact(ctx, cookie, name).await? {
                    return Ok(reconciled);
                }
                Err(error)
            }
        }
    }

    pub async fn find_folder_cid_exact(
        &self,
        ctx: &Ctx,
        cookie: &str,
        name: &str,
    ) -> Result<Option<String>, CloudError> {
        let account = self.key(ctx, cookie)?;
        let key = format!("{account}:{name}");
        if let Some(cached) = self.state.lock().folder_cid_cache.get(&key) {
            return Ok(Some(cached.clone()));
        }
        let listed = self
            .list_folder_items(ctx, cookie, "0", None, Some(50))
            .await?;
        self.key(ctx, cookie)?;
        let mut folders = Vec::new();
        for item in &listed.items {
            let item = safety::normalize_item(item, "0")?;
            if item.is_folder {
                folders.push(item);
            }
        }
        let named = |wanted: &str| {
            folders
                .iter()
                .filter(|f| f.name == wanted)
                .collect::<Vec<_>>()
        };
        {
            let now = self.now();
            let mut s = self.state.lock();
            for downloads in [YUN_DOWNLOADS_FOLDER, LEGACY_YUN_DOWNLOADS_FOLDER] {
                let k = format!("{account}:{downloads}");
                match named(downloads).as_slice() {
                    [] => {
                        s.folder_misses.insert(k, now);
                    }
                    [one] => {
                        s.folder_cid_cache.insert(k.clone(), one.id.clone());
                        s.folder_misses.remove(&k);
                    }
                    _ => {}
                }
            }
        }
        let matches = named(name);
        if matches.len() > 1 {
            return Err(fail(
                "Multiple cloud folders have the same name. Choose a unique download folder.",
                409,
            ));
        }
        if let Some(m) = matches.first() {
            self.state.lock().folder_cid_cache.insert(key, m.id.clone());
        }
        Ok(matches.first().map(|m| m.id.clone()))
    }

    pub async fn find_downloads_folder(
        &self,
        ctx: &Ctx,
        cookie: &str,
        name: &str,
    ) -> Result<Option<String>, CloudError> {
        let account = self.key(ctx, cookie)?;
        let key = format!("{account}:{name}");
        let now = self.now();
        {
            let s = self.state.lock();
            if let Some(cached) = s.folder_cid_cache.get(&key) {
                return Ok(Some(cached.clone()));
            }
            if s.folder_misses
                .get(&key)
                .is_some_and(|at| now - at < FOLDER_MISS_TTL)
            {
                return Ok(None);
            }
        }
        self.find_folder_cid_exact(ctx, cookie, name).await
    }

    pub async fn list_folder_items(
        &self,
        ctx: &Ctx,
        cookie: &str,
        cid: &str,
        limit: Option<i64>,
        max_pages: Option<i64>,
    ) -> Result<Listed, CloudError> {
        let cid = safety::id_str(cid, true)?;
        self.key(ctx, cookie)?;
        let limit = limit.unwrap_or(1000).clamp(1, 1000);
        let max_pages = max_pages.unwrap_or(10).clamp(1, 50);
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        let (mut offset, mut total): (f64, Option<f64>) = (0.0, None);
        for _ in 0..max_pages {
            let r = self
                .send(
                    ctx,
                    Req::get("https://webapi.115.com/files", 12000)
                        .query(&[
                            ("aid", "1".into()),
                            ("cid", cid.clone()),
                            ("o", "user_ptime".into()),
                            ("asc", "0".into()),
                            ("offset", jsv::f64_to_string(offset)),
                            ("show_dir", "1".into()),
                            ("limit", limit.to_string()),
                            ("format", "json".into()),
                        ])
                        .headers(self.headers(ctx, cookie, false)?),
                )
                .await?;
            let (rows, page_total) = safety::listing_page(&r.data, &cid)?;
            if total.is_some_and(|t| t != page_total) {
                return Err(fail(
                    "Cloud folder changed during listing. Refresh and retry.",
                    409,
                ));
            }
            total = Some(page_total);
            let n = rows.len();
            for row in rows {
                let key = safety::normalize_item(&row, &cid)?.id;
                if !seen.insert(key) {
                    return Err(fail(
                        "Cloud listing changed or repeated a page. Refresh and retry.",
                        409,
                    ));
                }
                items.push(row);
            }
            offset += n as f64;
            let t = page_total;
            if offset > t {
                return Err(fail(
                    "Cloud listing count is inconsistent. Refresh and retry.",
                    502,
                ));
            }
            if offset >= t {
                return Ok(Listed { items });
            }
            if n == 0 {
                return Err(fail("Cloud listing is incomplete.", 502));
            }
            self.pause(150).await;
        }
        Err(fail(
            "Cloud folder is too large for a complete listing.",
            413,
        ))
    }

    pub async fn get_video_meta(
        &self,
        ctx: &Ctx,
        cookie: &str,
        pickcode: &str,
    ) -> Result<super::bitrate::VideoMeta, CloudError> {
        let Some(pc) = super::bitrate::parse_pickcode(Some(&Value::String(pickcode.into()))) else {
            return Ok(super::bitrate::VideoMeta {
                play_long: 0.0,
                size: 0,
            });
        };
        let r = self
            .send(
                ctx,
                Req::get("https://webapi.115.com/files/video", 8000)
                    .query(&[("pickcode", pc)])
                    .headers(self.headers(ctx, cookie, false)?),
            )
            .await?;
        Ok(super::bitrate::video_meta_from_body(&r.data))
    }

    pub async fn get_play_seconds(
        &self,
        ctx: &Ctx,
        cookie: &str,
        pickcode: &str,
    ) -> Result<f64, CloudError> {
        match self.get_video_meta(ctx, cookie, pickcode).await {
            Ok(meta) => Ok(meta.play_long),
            Err(e) if e.is_cooldown() => Err(e),
            Err(_) => Ok(0.0),
        }
    }

    pub async fn get_offline_sign(
        &self,
        ctx: &Ctx,
        cookie: &str,
        max_age_ms: i64,
        report_network_errors: bool,
    ) -> Result<Option<Sign>, CloudError> {
        let account = self.key(ctx, cookie)?;
        {
            let s = self.state.lock();
            let cached = &s.offline_sign;
            if cached.account.as_deref() == Some(account.as_str())
                && jsv::truthy(Some(&cached.sign))
                && self.now() - cached.at < max_age_ms
            {
                return Ok(Some(cached.clone()));
            }

            if let Some((owner, at, error)) = &s.sign_timeout {
                if owner == &account && self.now() - at < SIGN_TIMEOUT_TTL {
                    return if report_network_errors {
                        Err(error.clone())
                    } else {
                        Ok(None)
                    };
                }
            }
        }
        let mut network_error: Option<CloudError> = None;
        let mut all_timed_out = true;
        for u in [
            "https://115.com/?ct=offline&ac=space",
            "https://115.com/web/lixian/?ct=lixian&ac=space",
        ] {
            crate::log::log(format!("[115 Offline Sign] Fetching sign from {u}..."));
            let result = async {
                self.send(
                    ctx,
                    Req::get(u, 12000).headers(self.headers(ctx, cookie, false)?),
                )
                .await
            }
            .await;
            all_timed_out &= result.as_ref().is_err_and(CloudError::timed_out);
            match result {
                Ok(r) => {
                    let d = &r.data;
                    let data = d.get("data");
                    let sign =
                        jsv::first_truthy(&[data.and_then(|x| x.get("sign")), d.get("sign")])
                            .cloned();
                    let time =
                        jsv::first_truthy(&[data.and_then(|x| x.get("time")), d.get("time")])
                            .cloned();
                    if let (Some(sign), Some(time)) = (sign, time) {
                        let fresh = Sign {
                            at: self.now(),
                            sign,
                            time,
                            account: Some(account.clone()),
                        };
                        let mut s = self.state.lock();
                        s.offline_sign = fresh.clone();
                        s.sign_timeout = None;
                        drop(s);
                        crate::log::log("[115 Offline Sign] Successfully obtained sign");
                        return Ok(Some(fresh));
                    }
                    crate::log::log(format!(
                        "[115 Offline Sign] Response structure invalid from {u}"
                    ));
                }
                Err(e) => {
                    if e.is_cooldown() {
                        return Err(e);
                    }
                    if !matches!(e.response, Some(401 | 403)) {
                        network_error = Some(e.clone());
                    }
                    crate::log::log(format!(
                        "[115 Offline Sign] Error fetching from {u}: {}",
                        e.message
                    ));
                }
            }
        }
        if let (true, Some(e)) = (all_timed_out, &network_error) {
            if self
                .key(ctx, cookie)
                .is_ok_and(|current| current == account)
            {
                self.state.lock().sign_timeout = Some((account.clone(), self.now(), e.clone()));
            }
        }
        if let (true, Some(e)) = (report_network_errors, network_error) {
            return Err(e);
        }
        Ok(None)
    }

    pub async fn fetch_offline_task_list(
        &self,
        ctx: &Ctx,
        cookie: &str,
        force: bool,
    ) -> Result<Arc<Vec<Value>>, CloudError> {
        let now = self.now();
        let account = self.key(ctx, cookie)?;
        if !force {
            let s = self.state.lock();
            if let (at, Some(data), Some(owner)) = &s.task_list_cache {
                if owner == &account && now - at < 1500 {
                    return Ok(data.clone());
                }
            }
        }
        let Some(st) = self.get_offline_sign(ctx, cookie, 120_000, false).await? else {
            return Err(fail("Could not obtain the 115 task-list token.", 502));
        };
        let list = super::task_list::fetch_all_tasks(
            |page| {
                let st = st.clone();
                async move {
                    let body = form(&[
                        ("page", page.to_string()),
                        ("sign", jsv::string(Some(&st.sign))),
                        ("time", jsv::string(Some(&st.time))),
                    ]);
                    let r = self
                        .send(
                            ctx,
                            Req::post(
                                "https://115.com/web/lixian/?ct=lixian&ac=task_lists",
                                body,
                                12000,
                            )
                            .headers(self.headers(ctx, cookie, true)?),
                        )
                        .await?;
                    Ok(r.data)
                }
            },
            100,
        )
        .await?;
        self.key(ctx, cookie)?;
        let list = Arc::new(list);
        let newly_done = {
            let mut state = self.state.lock();
            let prior: HashSet<_> = state
                .task_list_cache
                .1
                .as_ref()
                .filter(|_| state.task_list_cache.2.as_ref() == Some(&account))
                .into_iter()
                .flat_map(|tasks| tasks.iter())
                .filter(|task| remote_done(task) && !remote_failed(task))
                .map(task_hash)
                .collect();
            let done = list
                .iter()
                .filter(|task| remote_done(task) && !remote_failed(task))
                .map(task_hash)
                .filter(|hash| !hash.is_empty() && !prior.contains(hash))
                .collect();
            state.task_list_cache = (self.now(), Some(list.clone()), Some(account.clone()));
            done
        };
        if let Some(engine) = self.engine.upgrade() {
            let completed_ctx = Ctx {
                owner: Some(account),
            };
            if crate::engine::subtitles::downloads_completed(&engine, &completed_ctx, &newly_done)
                .await
                .is_err()
            {
                crate::log::log("[Subtitles] Could not wake completed downloads; scheduled retries remain active.");
            }
        }
        Ok(list)
    }

    pub async fn move_to_recycle(
        self: &Arc<Self>,
        ctx: &Ctx,
        cookie: &str,
        ids: &[Value],
        parent_cid: &Value,
    ) -> Result<Value, CloudError> {
        self.key(ctx, cookie)?;
        let parent = safety::id(Some(parent_cid), true)?;
        let mut protected = vec!["0".to_string()];
        protected.extend(
            self.find_downloads_folder(ctx, cookie, YUN_DOWNLOADS_FOLDER)
                .await?,
        );
        protected.extend(
            self.find_downloads_folder(ctx, cookie, LEGACY_YUN_DOWNLOADS_FOLDER)
                .await?,
        );
        let listing = self
            .list_folder_items(ctx, cookie, &parent, None, Some(50))
            .await?;
        let selected = safety::verify_recycle_ids(&listing.items, &parent, ids, &protected)?;
        self.key(ctx, cookie)?;
        let mut pairs: Vec<(String, String)> = vec![
            ("pid".into(), parent.clone()),
            ("ignore_warn".into(), "1".into()),
        ];
        for (i, v) in selected.iter().enumerate() {
            pairs.push((format!("fid[{i}]"), v.clone()));
        }
        let body = form(
            &pairs
                .iter()
                .map(|(k, v)| (k.as_str(), v.clone()))
                .collect::<Vec<_>>(),
        );
        let r = self
            .send(
                ctx,
                Req::post("https://webapi.115.com/rb/delete", body, 20000)
                    .headers(self.headers(ctx, cookie, true)?),
            )
            .await?;
        Ok(r.body_or_empty())
    }

    pub async fn find_item_by_name(
        &self,
        ctx: &Ctx,
        cookie: &str,
        parent_cid: &str,
        name: &str,
    ) -> Result<Option<Item>, CloudError> {
        if name.nfkc().collect::<String>().trim().is_empty() {
            return Ok(None);
        }
        let rows = self.folder_rows(ctx, cookie, parent_cid).await?;
        match_item_by_name(&rows, name)
    }

    async fn folder_rows(
        &self,
        ctx: &Ctx,
        cookie: &str,
        parent_cid: &str,
    ) -> Result<Vec<Item>, CloudError> {
        let listed = self
            .list_folder_items(ctx, cookie, parent_cid, None, Some(50))
            .await?;
        listed
            .items
            .iter()
            .map(|i| safety::normalize_item(i, parent_cid))
            .collect::<Result<Vec<_>, _>>()
    }

    pub fn update_tracked(&self, task: &Value) -> Option<Tracked> {
        let hash = task_hash(task);
        if hash.is_empty() {
            return None;
        }
        let current = self.current_session();
        let mut s = self.state.lock();
        let tracked = s.offline_tasks.get_mut(&hash)?;
        if Some(&tracked.owner) != current.as_ref() {
            return None;
        }
        tracked.percent = tracked.percent.max(parse_percent(task));
        let delete_id = delete_id(task);
        if !delete_id.is_empty() {
            tracked.delete_file_id = Some(delete_id);
        }
        let file_id = task_file_id(task);
        if !file_id.is_empty() {
            tracked.task_file_id = Some(file_id);
        }
        if remote_failed(task) {
            tracked.failed = true;
            tracked.done = false;
            tracked.status = "failed".into();
        } else if remote_done(task) {
            tracked.done = true;
            tracked.failed = false;
            tracked.status = "done".into();
        } else {
            tracked.status = "downloading".into();
        }
        if jsv::truthy(task.get("name")) {
            tracked.name = task["name"].clone();
        }
        if jsv::truthy(task.get("wp_path_id")) {
            tracked.parent_cid = Value::String(jsv::string(task.get("wp_path_id")));
        }
        let root = root_name(task);
        if !root.is_empty() {
            tracked.root_name = Value::String(root);
        }
        Some(tracked.clone())
    }

    async fn refresh_location(
        &self,
        ctx: &Ctx,
        cookie: &str,
        task: Tracked,
        listings: &mut HashMap<String, Result<Vec<Item>, CloudError>>,
    ) -> Result<(), CloudError> {
        if !task.done || task.failed {
            return Ok(());
        }
        let parent = jsv::digits(&jsv::string_or_empty(Some(&task.parent_cid)));
        let root = jsv::string_or_empty(jsv::first_truthy(&[
            Some(&task.root_name),
            Some(&task.name),
        ]))
        .trim()
        .to_string();
        if parent.is_empty() || root.is_empty() || (task.cloud_ready && task.root_id.is_some()) {
            return Ok(());
        }
        if !listings.contains_key(&parent) {
            let rows = self.folder_rows(ctx, cookie, &parent).await;
            listings.insert(parent.clone(), rows);
        }
        let result = match &listings[&parent] {
            Ok(rows) => match_item_by_name(rows, &root),
            Err(error) => Err(error.clone()),
        };
        self.key(ctx, cookie)?;
        let current = self.current_session();
        let mut s = self.state.lock();
        let Some(t) = s
            .offline_tasks
            .get_mut(&task.hash)
            .filter(|t| t.seq == task.seq && Some(&t.owner) == current.as_ref())
        else {
            return Ok(());
        };
        match result {
            Ok(found) => {
                if let Some(found) = found {
                    t.root_id = Some(found.id.clone());
                    t.root_name = Value::String(if found.name.is_empty() {
                        root
                    } else {
                        found.name.clone()
                    });
                    t.cloud_ready = true;
                    t.cloud_missing = false;
                    t.cloud_error = String::new();
                } else {
                    t.cloud_ready = false;
                    t.cloud_missing = true;
                }
            }
            Err(err) => t.cloud_error = err.message,
        }
        Ok(())
    }

    pub async fn refresh_tracked_offline_tasks(&self, ctx: &Ctx) {
        let refresh_owner = self.current_session();
        {
            let mut s = self.state.lock();
            if !s
                .offline_tasks
                .values()
                .any(|t| Some(&t.owner) == refresh_owner.as_ref())
                || (s.refresh_running.is_some() && s.refresh_running == refresh_owner)
            {
                return;
            }
            s.refresh_running = refresh_owner.clone();
        }
        let result: Result<(), CloudError> = async {
            if self.now() < self.offline_backoff_until() || self.gate.remaining_ms() > 0 {
                return Ok(());
            }
            let ck = self.read_latest(ctx).await?;
            if !ck.ok() {
                return Ok(());
            }
            let cookie = ck.header().to_string();
            let list = self.fetch_offline_task_list(ctx, &cookie, false).await?;
            self.key(ctx, &cookie)?;
            {
                let listed = list
                    .iter()
                    .map(task_hash)
                    .filter(|h| !h.is_empty())
                    .collect();
                let mut s = self.state.lock();
                s.drop_finished_cancellations(&listed, refresh_owner.as_ref());
                s.drop_vanished_downloads(&listed, refresh_owner.as_ref(), self.now());
            }
            let mut listings = HashMap::new();
            for t in list.iter() {
                self.key(ctx, &cookie)?;
                if let Some(updated) = self.update_tracked(t) {
                    if updated.done {
                        self.refresh_location(ctx, &cookie, updated, &mut listings)
                            .await?;
                    }
                }
                self.key(ctx, &cookie)?;
            }
            Ok(())
        }
        .await;
        let mut s = self.state.lock();
        if let Err(e) = result {
            if e.rate_limited() {
                s.offline_backoff_until = self.now() + 15000;
            }
        }
        if s.refresh_running == refresh_owner {
            s.refresh_running = None;
        }
    }

    pub fn ensure_poller(self: &Arc<Self>, ctx: &Ctx) {
        let generation = {
            let mut s = self.state.lock();
            if s.poller_running {
                return;
            }
            s.poller_running = true;
            s.poller += 1;
            s.poller
        };
        let me = Arc::downgrade(self);
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval_at(
                tokio::time::Instant::now() + Duration::from_secs(15),
                Duration::from_secs(15),
            );
            loop {
                interval.tick().await;
                let Some(cloud) = me.upgrade() else { return };
                if cloud.state.lock().poller != generation {
                    return;
                }
                cloud.refresh_tracked_offline_tasks(&ctx).await;
                let current = cloud.current_session();
                let mut s = cloud.state.lock();
                if s.poller != generation {
                    return;
                }
                s.prune_foreign_tasks(current.as_ref());
                s.expire_terminal(cloud.now());

                if s.offline_tasks.is_empty() || !s.needs_polling_for(current.as_ref()) {
                    s.poller_running = false;
                    return;
                }
            }
        });
    }
}

static SPACES: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());

pub(crate) fn match_item_by_name(rows: &[Item], name: &str) -> Result<Option<Item>, CloudError> {
    let wanted: String = name.nfkc().collect::<String>().trim().to_string();
    if wanted.is_empty() {
        return Ok(None);
    }
    let exact: Vec<&Item> = rows.iter().filter(|i| i.name == wanted).collect();
    let norm = |v: &str| {
        SPACES
            .replace_all(&v.nfkc().collect::<String>(), " ")
            .trim()
            .to_lowercase()
    };
    let matches: Vec<&Item> = if !exact.is_empty() {
        exact
    } else {
        rows.iter()
            .filter(|i| norm(&i.name) == norm(&wanted))
            .collect()
    };
    if matches.len() > 1 {
        return Err(fail(
            "Cloud name match is ambiguous. Refresh and select the exact item.",
            409,
        ));
    }
    Ok(matches.first().map(|i| (*i).clone()))
}

pub fn base32_btih_to_hex(value: &str) -> Option<String> {
    const ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let text = value.trim().trim_end_matches('=').to_uppercase();
    if text.len() != 32
        || !text
            .bytes()
            .all(|b| b.is_ascii_uppercase() || (b'2'..=b'7').contains(&b))
    {
        return None;
    }
    let (mut bits, mut buffer, mut bytes) = (0u32, 0u64, Vec::new());
    for c in text.chars() {
        let n = ALPHABET.find(c)? as u64;
        buffer = ((buffer << 5) | n) & 0xffff_ffff;
        bits += 5;
        if bits >= 8 {
            bytes.push(((buffer >> (bits - 8)) & 0xff) as u8);
            bits -= 8;
        }
    }
    (bytes.len() == 20).then(|| hex::encode(bytes))
}

fn is_hex40(v: &str) -> bool {
    v.len() == 40 && v.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_hex32(v: &str) -> bool {
    v.len() == 32 && v.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn ed2k_identity(link: &str) -> Option<String> {
    static ED2K: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?i)^ed2k://\|file\|[^|]*\|\d+\|([a-f0-9]{32})\|").unwrap());
    ED2K.captures(link.trim())
        .map(|m| format!("ed2k:{}", m[1].to_lowercase()))
}

pub fn normalize_offline_hash(raw: Option<&Value>) -> Option<String> {
    let value = jsv::string_if_truthy(raw);
    let value = value.trim();
    if is_hex40(value) {
        return Some(value.to_lowercase());
    }
    if let Some(hex) = value
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("ed2k:"))
        .and_then(|_| value.get(5..))
        .filter(|h| is_hex32(h))
    {
        return Some(format!("ed2k:{}", hex.to_lowercase()));
    }
    base32_btih_to_hex(value)
}

pub fn offline_task_identity(raw: Option<&Value>) -> Option<String> {
    let value = jsv::string_if_truthy(raw);
    let value = value.trim();
    if is_hex32(value) {
        return Some(format!("ed2k:{}", value.to_lowercase()));
    }
    normalize_offline_hash(raw)
}

pub fn provider_task_hash(hash: &str) -> String {
    hash.get(..5)
        .filter(|p| p.eq_ignore_ascii_case("ed2k:"))
        .map_or(hash, |_| &hash[5..])
        .to_string()
}

pub fn task_fingerprint(task: &Value) -> Option<String> {
    let hash = task_hash(task);
    if hash.is_empty() {
        return None;
    }
    let created = safety::id(task.get("add_time"), false).ok()?;
    let parent = safety::id(task.get("wp_path_id"), false).ok()?;
    Some(json!([hash, created, parent]).to_string())
}

pub fn task_hash(task: &Value) -> String {
    if !task.is_object() {
        return String::new();
    }
    let mut ed2k = String::new();
    for key in [
        "info_hash",
        "infoHash",
        "hash",
        "task_hash",
        "url_hash",
        "bt_hash",
        "btih",
    ] {
        let value = task.get(key);
        let text = jsv::string_if_truthy(value);

        if is_hex32(&text) {
            if ed2k.is_empty() {
                ed2k = format!("ed2k:{}", text.to_lowercase());
            }
            continue;
        }
        if let Some(hash) = normalize_offline_hash(value) {
            return hash;
        }
    }
    ed2k
}

fn first_digits(task: &Value, keys: &[&str]) -> String {
    if !task.is_object() {
        return String::new();
    }
    keys.iter()
        .map(|k| jsv::digits(&jsv::string_if_truthy(task.get(*k))))
        .find(|id| !id.is_empty())
        .unwrap_or_default()
}

pub fn delete_id(task: &Value) -> String {
    first_digits(
        task,
        &[
            "delete_file_id",
            "deleteFileId",
            "delete_fid",
            "del_file_id",
            "delFileId",
        ],
    )
}

pub fn task_file_id(task: &Value) -> String {
    first_digits(
        task,
        &["file_id", "fileId", "fid", "fc_id", "file_id_encode", "cid"],
    )
}

pub fn root_name(task: &Value) -> String {
    if !task.is_object() {
        return String::new();
    }
    let raw = jsv::string_if_truthy(jsv::first_truthy(&[
        task.get("del_path"),
        task.get("delPath"),
    ]));
    let raw: String = raw.nfkc().collect::<String>().replace('\\', "/");
    let clean = raw.trim().trim_matches('/');
    if !clean.is_empty() {
        let segments: Vec<&str> = clean
            .split('/')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let first = segments.first().copied().unwrap_or("");
        if first == YUN_DOWNLOADS_FOLDER || first == LEGACY_YUN_DOWNLOADS_FOLDER {
            if let Some(second) = segments.get(1) {
                return second.to_string();
            }
        } else if !first.is_empty() {
            return first.to_string();
        }
    }
    let name = jsv::string_if_truthy(jsv::first_truthy(&[
        task.get("name"),
        task.get("file_name"),
        task.get("title"),
    ]));
    name.nfkc().collect::<String>().trim().to_string()
}

pub fn parse_percent(task: &Value) -> f64 {
    let raw = ["percentDone", "percent_done", "percent", "progress"]
        .iter()
        .map(|k| task.get(*k))
        .find(|v| !matches!(v, None | Some(Value::Null)))
        .flatten();
    let text = jsv::string_or_empty(raw).replace('%', "");
    let n = parse_float(&text);
    if !n.is_finite() {
        return 0.0;
    }
    super::bitrate::js_round(n).clamp(0.0, 100.0)
}

pub fn parse_float(text: &str) -> f64 {
    static FLOAT: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"^[+-]?(Infinity|[0-9]+\.?[0-9]*([eE][+-]?[0-9]+)?|\.[0-9]+([eE][+-]?[0-9]+)?)")
            .unwrap()
    });
    let t = text.trim_start();
    match FLOAT.find(t) {
        Some(m) if m.as_str().ends_with("Infinity") => {
            if m.as_str().starts_with('-') {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }
        }
        Some(m) => m.as_str().parse().unwrap_or(f64::NAN),
        None => f64::NAN,
    }
}

pub fn remote_done(task: &Value) -> bool {
    jsv::parse_int(task.get("status")) == Some(2)
        || parse_percent(task) >= 100.0
        || task.get("done") == Some(&Value::Bool(true))
}

pub fn remote_failed(task: &Value) -> bool {
    jsv::parse_int(task.get("status")) == Some(-1) || task.get("failed") == Some(&Value::Bool(true))
}

pub fn find_task_by_hash<'a>(list: &'a [Value], hash: &str) -> Option<&'a Value> {
    if hash.is_empty() {
        return None;
    }
    list.iter().find(|t| task_hash(t) == hash)
}

pub fn received_id(data: &Value) -> String {
    let nested = data.get("data").cloned().unwrap_or(Value::Null);
    for source in [data, &nested] {
        for key in ["file_id", "fid", "cid", "to_cid", "to_file_id"] {
            let id = jsv::digits(&jsv::string_if_truthy(source.get(key)));
            if !id.is_empty() {
                return id;
            }
        }
    }
    String::new()
}

pub fn decode_uri_component(s: &str) -> Result<String, CloudError> {
    let bytes = s.as_bytes();
    let hex = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_hexdigit);
    if bytes
        .iter()
        .enumerate()
        .any(|(i, &b)| b == b'%' && !(hex(i + 1) && hex(i + 2)))
    {
        return Err(CloudError::plain("URI malformed"));
    }
    percent_encoding::percent_decode_str(s)
        .decode_utf8()
        .map(|c| c.into_owned())
        .map_err(|_| CloudError::plain("URI malformed"))
}

static TITLE_UNSAFE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"[/\\:|*?"<>]"#).unwrap());

pub fn clean_title_for_magnet(title: &str) -> String {
    if title.is_empty() {
        return String::new();
    }

    let mut clean = title.split('/').next().unwrap_or("").trim().to_string();

    if clean.encode_utf16().count() > 100 {
        clean = jsv::slice_utf16(&clean, 100).trim().to_string();
    }

    let clean = TITLE_UNSAFE.replace_all(&clean, " ");
    SPACES.replace_all(&clean, " ").trim().to_string()
}

pub struct Normalized {
    pub magnet: String,
    pub hash: String,
}

static XT: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)((?:^|[?&])xt=urn:btih:)([^&]+)").unwrap());
static DN: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)((?:^|[?&])dn=)([^&]+)").unwrap());

const TRACKERS: [&str; 7] = [
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://tracker.coppersurfer.tk:6969/announce",
    "udp://tracker.openbittorrent.com:80/announce",
    "udp://open.demonii.com:1337/announce",
    "udp://tracker.leechers-paradise.org:6969/announce",
    "udp://tracker.internetwarriors.net:1337/announce",
    "udp://exodus.desync.com:6969/announce",
];

pub fn normalize_magnet(
    raw: Option<&Value>,
    title: Option<&Value>,
) -> Result<Result<Normalized, &'static str>, CloudError> {
    let text = jsv::string_if_truthy(raw).trim().replace("&amp;", "&");
    if text.starts_with("ed2k://") {
        return Ok(match ed2k_identity(&text) {
            Some(hash) => Ok(Normalized { magnet: text, hash }),
            None => Err("eD2k link is missing its file hash."),
        });
    }
    if !text.starts_with("magnet:") {
        return Ok(Err(
            "Link is not a supported 115 offline-download link yet.",
        ));
    }
    let Some(m) = XT.captures(&text) else {
        return Ok(Err("Magnet link is missing a BTIH hash."));
    };
    let raw_hash = decode_uri_component(&m[2])?.trim().to_string();
    let hex = if is_hex40(&raw_hash) {
        Some(raw_hash.to_lowercase())
    } else {
        base32_btih_to_hex(&raw_hash)
    };
    let Some(hex) = hex else {
        return Ok(Err("Magnet link has an invalid BTIH hash."));
    };
    let mut magnet = XT
        .replacen(&text, 1, |c: &regex::Captures| format!("{}{}", &c[1], hex))
        .into_owned();

    if let Some(dn) = DN.captures(&magnet) {
        let raw_dn = decode_uri_component(&dn[2])?.trim().to_string();
        let cleaned = clean_title_for_magnet(&raw_dn);
        if !cleaned.is_empty() {
            magnet = DN
                .replacen(&magnet, 1, |c: &regex::Captures| {
                    format!("{}{}", &c[1], encode_uri_component(&cleaned))
                })
                .into_owned();
        }
    } else if jsv::truthy(title) {
        let cleaned = clean_title_for_magnet(&jsv::string(title));
        if !cleaned.is_empty() {
            magnet.push_str(&format!("&dn={}", encode_uri_component(&cleaned)));
        }
    }

    if !magnet.contains("&tr=") {
        for tr in TRACKERS {
            magnet.push_str(&format!("&tr={}", encode_uri_component(tr)));
        }
    }
    Ok(Ok(Normalized { magnet, hash: hex }))
}

pub fn tracked_json(t: &Tracked) -> Value {
    let mut m = Map::new();
    m.insert("hash".into(), json!(t.hash));
    m.insert("name".into(), t.name.clone());
    m.insert("percent".into(), jsv::num(t.percent));
    m.insert("status".into(), json!(t.status));
    m.insert("done".into(), json!(t.done));
    m.insert("failed".into(), json!(t.failed));

    m.insert(
        "fileId".into(),
        json!(t.task_file_id.clone().filter(|v| !v.is_empty())),
    );
    m.insert(
        "deleteFileId".into(),
        json!(t.delete_file_id.clone().filter(|v| !v.is_empty())),
    );
    m.insert(
        "rootId".into(),
        json!(t.root_id.clone().filter(|v| !v.is_empty())),
    );
    m.insert(
        "rootName".into(),
        if jsv::truthy(Some(&t.root_name)) {
            t.root_name.clone()
        } else {
            Value::Null
        },
    );
    m.insert("cloudReady".into(), json!(t.cloud_ready));
    m.insert("cloudMissing".into(), json!(t.cloud_missing));
    m.insert("cloudError".into(), json!(t.cloud_error));
    Value::Object(m)
}
