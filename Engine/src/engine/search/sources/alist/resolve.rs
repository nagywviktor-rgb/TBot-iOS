use super::request::{alist_request, alist_send};
use super::{
    cached_resolution, capture_owner, ensure_owner, ensure_revision, host, is_torrent_name,
    js_concat, magnet_for, needs_size, recently_failed, remember_failed_size, remember_resolution,
    revision, state, ResolutionGuard, ResolutionWork, Resolved, State, SEED_ROOT,
};
use crate::engine::search::crawl_utils::{
    assert_torrent_payload, limit_concurrency_with_pacing, torrent_metadata,
};
use crate::engine::search::http::Req;
use crate::engine::search::task::{
    current_signal, delay, guarded, throw_if_cancelled, with_signal, CrawlError, CrawlResult,
    Signal,
};
use crate::engine::search::util::{
    format_bytes, js_string, number, str_or_empty, truthy, truthy_opt, Row,
};
use crate::engine::search::Log;
use crate::engine::Shared;
use crate::log::log as console_log;
use crate::re;
use futures::FutureExt;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;

async fn resolve_path(engine: &Shared, path: &str) -> CrawlResult<Option<String>> {
    let response = alist_request(
        engine,
        &format!("{}/api/fs/get", host(engine)),
        json!({ "path": path }),
        30_000,
    )
    .await;

    throw_if_cancelled()?;

    let response = response?;
    let data = response.data();
    if super::status_code(&data) == Some(200) {
        if let Some(raw) = data
            .get("data")
            .and_then(|d| d.get("raw_url"))
            .filter(|v| truthy(v))
        {
            return Ok(Some(js_string(Some(raw))));
        }
    }
    Ok(None)
}

fn unverified(message: &str) -> CrawlError {
    CrawlError::new(message).code("ALIST_IDENTITY_UNVERIFIED")
}

pub async fn get_raw_url(engine: &Shared, file_path: &str) -> CrawlResult<Option<String>> {
    throw_if_cancelled()?;

    if let Some(direct) = resolve_path(engine, file_path).await? {
        return Ok(Some(direct));
    }

    if !file_path.starts_with(SEED_ROOT) {
        if let Some(prefixed) = resolve_path(engine, &format!("{SEED_ROOT}{file_path}")).await? {
            return Ok(Some(prefixed));
        }
    }

    let base = file_path.rsplit('/').next().unwrap_or("").to_string();
    let name_no_ext = re!(r"(?i)\.torrent$").replace(&base, "").into_owned();
    if name_no_ext.is_empty() {
        return Ok(None);
    }

    let size_suffix = re!(r"(?i)\s+[0-9]+(?:\.[0-9]+)?\s*[KMGT]B$");
    let mut queries: Vec<String> = Vec::new();
    let no_size = size_suffix.replace(&name_no_ext, "").trim().to_string();
    if !no_size.is_empty() {
        queries.push(no_size);
    }
    let after_bracket = size_suffix
        .replace(name_no_ext.rsplit(']').next().unwrap_or(""), "")
        .trim()
        .to_string();
    if !after_bracket.is_empty()
        && after_bracket.encode_utf16().count() >= 6
        && !queries.contains(&after_bracket)
    {
        queries.push(after_bracket);
    }

    let mut candidates: Vec<Value> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let search_url = format!("{}/api/fs/search", host(engine));
    for q in &queries {
        let mut complete = false;
        let mut fetched: usize = 0;
        let mut expected_total: Option<f64> = None;
        let mut query_paths: HashSet<String> = HashSet::new();
        for page in 1..=10 {
            let response = alist_request(
                engine,
                &search_url,
                json!({ "parent": "/", "keywords": q, "page": page, "per_page": 50 }),
                20_000,
            )
            .await;
            throw_if_cancelled()?;
            let response = response.map_err(|error| match error.code.as_deref() {
                Some("ALIST_AUTH_FAILED") | Some("ALIST_CREDENTIALS_CHANGED") => error,
                _ => unverified(
                    "AList could not verify the selected release because its index is unavailable.",
                ),
            })?;
            let body = response.data();
            let data = body.get("data").filter(|d| d.is_object());
            let items = match (
                super::status_code(&body) == Some(200),
                data.and_then(|d| d.get("content")),
            ) {
                (true, Some(Value::Array(items))) => items.clone(),

                (true, Some(Value::Null)) => Vec::new(),
                _ => return Err(unverified("AList returned an invalid relocation search.")),
            };
            for it in &items {
                let identity = format!(
                    "{}/{}",
                    str_or_empty(it.get("parent")),
                    str_or_empty(it.get("name"))
                );
                if !query_paths.insert(identity) {
                    return Err(unverified("AList repeated a relocation page; the selected release could not be verified."));
                }
            }
            fetched += items.len();
            for it in &items {
                let key = format!(
                    "{}/{}",
                    js_concat(it.get("parent")),
                    js_concat(it.get("name"))
                );
                if truthy_opt(it.get("is_dir")) || !is_torrent_name(it) || seen_names.contains(&key)
                {
                    continue;
                }
                seen_names.insert(key);
                candidates.push(it.clone());
            }
            let raw_total = data.and_then(|d| d.get("total"));
            if raw_total.is_some_and(|t| !t.is_null()) {
                let total = number(raw_total);
                let safe_integer =
                    total.is_finite() && total.fract() == 0.0 && total.abs() <= 9007199254740991.0;
                if !safe_integer
                    || total < 0.0
                    || fetched as f64 > total
                    || expected_total.is_some_and(|e| e != total)
                {
                    return Err(unverified(
                        "AList relocation results changed or are incomplete. Retry the lookup.",
                    ));
                }
                expected_total = Some(total);
            }
            let done = match expected_total {
                Some(expected) => fetched as f64 == expected,
                None => items.len() < 50,
            };
            if done {
                complete = true;
                break;
            }
            if items.is_empty() {
                break;
            }
        }
        if !complete {
            return Err(unverified("AList relocation search is incomplete; the selected release could not be verified."));
        }
        if candidates
            .iter()
            .any(|it| it.get("name").and_then(Value::as_str) == Some(base.as_str()))
        {
            break;
        }
    }
    let exact: Vec<&Value> = candidates
        .iter()
        .filter(|it| it.get("name").and_then(Value::as_str) == Some(base.as_str()))
        .collect();
    if exact.len() != 1 {
        return Err(unverified(if exact.is_empty() {
            "AList could not locate the exact selected release."
        } else {
            "AList relocation is ambiguous; the selected release could not be verified."
        }));
    }
    let pick = exact[0];

    let parent = match pick.get("parent").filter(|p| truthy(p)) {
        Some(p) => js_string(Some(p)),
        None => "/".into(),
    };
    let real_path = format!(
        "{}{base}",
        if parent.ends_with('/') {
            parent
        } else {
            format!("{parent}/")
        }
    );
    if real_path != file_path {
        console_log(format!("[AList self-heal] \"{base}\" → \"{real_path}\""));
    }
    resolve_path(engine, &real_path).await
}

pub(super) async fn resolve_pending_sizes_in_background(
    engine: Shared,
    rows: Vec<Row>,
    log: Log,
) -> CrawlResult<()> {
    throw_if_cancelled()?;
    let shared_state = state(&engine);
    let mut stubs: Vec<Row> = rows.into_iter().filter(needs_size).collect();
    let before = stubs.len();
    stubs.retain(|stub| {
        !stub
            .get("alist_path")
            .and_then(Value::as_str)
            .is_some_and(|path| recently_failed(&shared_state, path))
    });
    if stubs.len() < before {
        log(&format!(
            "AList background: skipping {} stubs whose size check failed in the last 10 minutes.",
            before - stubs.len()
        ));
    }
    if stubs.is_empty() {
        return Ok(());
    }

    log(&format!(
        "AList background: starting size resolution for {} stubs...",
        stubs.len()
    ));
    let tasks: Vec<_> = stubs
        .into_iter()
        .map(|stub| {
            let engine = engine.clone();
            let log = log.clone();
            let shared_state = shared_state.clone();
            move || async move {
                let result: CrawlResult<()> = async {
                    throw_if_cancelled()?;
                    let rows = engine
                        .db
                        .all("SELECT id, title, size_bytes, size_text, alist_path, magnet_link FROM torrents WHERE info_hash = ?", vec![stub.get("info_hash").cloned().unwrap_or(Value::Null)])
                        .await
                        .map_err(CrawlError::new)?;
                    let Some(db_row) = rows.into_iter().next() else { return Ok(()) };
                    let magnet = str_or_empty(db_row.get("magnet_link"));
                    if !magnet.starts_with("pending:alist:") {
                        return Ok(());
                    }

                    let size = number(db_row.get("size_bytes"));
                    if !truthy_opt(db_row.get("size_bytes")) || size <= 1024.0 * 1024.0 {
                        let clean_path = match db_row.get("alist_path").filter(|p| truthy(p)) {
                            Some(p) => js_string(Some(p)),
                            None => magnet["pending:alist:".len()..].to_string(),
                        };
                        let title = str_or_empty(db_row.get("title"));
                        if recently_failed(&shared_state, &clean_path) {
                            return Ok(());
                        }
                        let started_revision = revision(&shared_state);
                        let resolved = match resolve_priority(&engine, &clean_path, &title, None,false).await {
                            Ok(resolved) => resolved,
                            Err(err) => {

                                if throw_if_cancelled().is_ok() && !err.code_is("ALIST_CREDENTIALS_CHANGED") && !err.code_is("ALIST_PREEMPTED") {
                                    remember_failed_size(&shared_state, started_revision, &clean_path);
                                }
                                return Err(err);
                            }
                        };
                        if resolved.size_bytes != 0 {
                            throw_if_cancelled()?;
                            engine
                                .db
                                .run("UPDATE torrents SET size_bytes = ?, size_text = ? WHERE id = ? AND alist_path = ?", vec![json!(resolved.size_bytes), json!(format_bytes(resolved.size_bytes as f64)), db_row.get("id").cloned().unwrap_or(Value::Null),json!(clean_path)])
                                .await
                                .map_err(CrawlError::new)?;
                            log(&format!("AList background: updated size for \"{title}\" to {}", format_bytes(resolved.size_bytes as f64)));
                        }
                    }
                    Ok(())
                }
                .await;
                if let Err(err) = result {
                    if throw_if_cancelled().is_ok() {
                        log(&format!("AList background: failed to resolve size for \"{}\": {}", str_or_empty(stub.get("title")), err.message));
                    }
                }
            }
        })
        .collect();
    guarded(None, async {
        limit_concurrency_with_pacing(tasks, 3, 100).await;
        Ok(())
    })
    .await
}

pub async fn resolve_magnet(
    engine: &Shared,
    file_path: &str,
    title: &str,
    log: Option<&Log>,
) -> CrawlResult<Resolved> {
    resolve_priority(engine, file_path, title, log, true).await
}

async fn resolve_priority(
    engine: &Shared,
    file_path: &str,
    title: &str,
    log: Option<&Log>,
    foreground: bool,
) -> CrawlResult<Resolved> {
    throw_if_cancelled()?;
    let state = state(engine);
    let owner = capture_owner(engine, &state);
    let file_path = super::scoped_path(file_path, &owner.account.scope)?;
    let result = super::EXPECTED_SCOPE
        .scope(
            owner.account.scope.clone(),
            resolve_scoped(engine, &state, file_path, title, log, foreground),
        )
        .await?;
    ensure_owner(engine, &state, &owner)?;
    Ok(result)
}

async fn resolve_scoped(
    engine: &Shared,
    state: &Arc<State>,
    file_path: &str,
    title: &str,
    log: Option<&Log>,
    foreground: bool,
) -> CrawlResult<Resolved> {
    if let Some(resolved) = cached_resolution(state, file_path, title) {
        return Ok(resolved);
    }
    let key = (revision(state), file_path.to_string());
    // Never drop the last Arc under the map lock. Its guard removes the entry.
    let mut preempted = Vec::new();
    let joined = {
        let mut pending = state.resolving.lock();
        if foreground {
            for (other, (_, work)) in pending.iter() {
                if other != &key {
                    if let Some(work) = work.upgrade() {
                        if !work.priority.load(Ordering::Acquire) {
                            work.cancel.abort(
                                CrawlError::new("Size check yielded to Save.")
                                    .code("ALIST_PREEMPTED"),
                            );
                        }
                        preempted.push(work);
                    }
                }
            }
        }
        let prior = pending.get(&key).and_then(|(_, work)| work.upgrade());
        let usable = prior.as_ref().is_some_and(|work| !work.cancel.aborted());
        if usable {
            let work = prior.unwrap();
            if foreground {
                work.priority.store(true, Ordering::Release);
            }
            work
        } else {
            preempted.extend(prior);
            if let Some(resolved) = cached_resolution(state, file_path, title) {
                return Ok(resolved);
            }
            let id = state.next_resolution.fetch_add(1, Ordering::Relaxed);
            let guard = ResolutionGuard {
                state: state.clone(),
                key: key.clone(),
                id,
            };
            let engine = engine.clone();
            let state = state.clone();
            let path = file_path.to_string();
            let title = title.to_string();
            let log = log.cloned().map(|log| {
                let caller = current_signal();
                Arc::new(move |message: &str| {
                    if !caller.as_ref().is_some_and(|signal| signal.aborted()) {
                        log(message);
                    }
                }) as Log
            });
            let started_revision = key.0;
            let cancel = Signal::new();
            let inner = cancel.clone();
            let scope = super::EXPECTED_SCOPE.with(Clone::clone);
            let result = async move {
                let _guard = guard;

                super::EXPECTED_SCOPE
                    .scope(
                        scope,
                        with_signal(
                            inner.clone(),
                            inner.race(resolve_unshared(
                                &engine,
                                &state,
                                &path,
                                &title,
                                log.as_ref(),
                                started_revision,
                            )),
                        ),
                    )
                    .await
            }
            .boxed()
            .shared();
            let work = Arc::new(ResolutionWork {
                priority: std::sync::atomic::AtomicBool::new(foreground),
                cancel,
                result,
            });
            pending.insert(key.clone(), (id, Arc::downgrade(&work)));
            work
        }
    };
    drop(preempted);
    let resolved = guarded(None, joined.result.clone()).await?;
    capture_owner(engine, state);
    ensure_revision(state, key.0)?;
    Ok(Resolved {
        magnet_link: magnet_for(&resolved.info_hash, title),
        ..resolved
    })
}

async fn resolve_unshared(
    engine: &Shared,
    state: &Arc<State>,
    file_path: &str,
    title: &str,
    log: Option<&Log>,
    started_revision: u64,
) -> CrawlResult<Resolved> {
    let _slot = guarded(None, async { Ok(state.download_lock.lock().await) }).await?;
    let owner = capture_owner(engine, state);
    super::check_scope(&owner.account.scope)?;
    ensure_revision(state, started_revision)?;

    if let Some(resolved) = cached_resolution(state, file_path, title) {
        return Ok(resolved);
    }
    let mut last_err: Option<CrawlError> = None;
    for attempt in 0..5u64 {
        throw_if_cancelled()?;
        ensure_owner(engine, state, &owner)?;
        match resolve_once(engine, file_path, title).await {
            Ok(resolved) => {
                ensure_owner(engine, state, &owner)?;
                remember_resolution(state, started_revision, file_path, &resolved);
                return Ok(resolved);
            }
            Err(err) => {
                throw_if_cancelled()?;
                ensure_owner(engine, state, &owner)?;
                if let Some(log) = log {
                    log(&format!(
                        "resolveAListMagnet attempt {} failed: {}",
                        attempt + 1,
                        err.message
                    ));
                }

                if crate::engine::search::scheduler::is_rate_limit_error(&err) {
                    return Err(err);
                }
                if [
                    "ALIST_IDENTITY_UNVERIFIED",
                    "ALIST_AUTH_FAILED",
                    "ALIST_LOGIN_FAILED",
                    "UNSUPPORTED_TORRENT_VERSION",
                    "TBOT_INVALID_SOURCE_BODY",
                    "ECONNREFUSED",
                    "ENOTFOUND",
                ]
                .iter()
                .any(|code| err.code_is(code))
                {
                    last_err = Some(err);
                    break;
                }

                let is_concurrency_err = err.status == Some(403)
                    && js_string(err.data.as_deref()).contains("ExceedMaxConcurrency");
                if is_concurrency_err {
                    last_err = Some(CrawlError::new("AList file host is busy (download limit reached). Please retry shortly.").code("ALIST_DOWNLOAD_BUSY"));
                    if attempt < 4 {
                        delay((3000 * (attempt + 1)).min(12_000)).await?;
                    }
                } else {
                    last_err = Some(err);
                    if attempt < 4 {
                        delay(1500 * (attempt + 1)).await?;
                    }
                }
            }
        }
    }
    Err(last_err
        .unwrap_or_else(|| CrawlError::new("Failed to resolve AList magnet after attempts")))
}

pub fn missing_file_error(file_path: &str) -> CrawlError {
    CrawlError::new(format!("Could not get raw URL for AList path: {file_path}"))
        .code(MISSING_FILE_CODE)
}
pub const MISSING_FILE_CODE: &str = "ALIST_FILE_MISSING";

async fn resolve_once(engine: &Shared, file_path: &str, title: &str) -> CrawlResult<Resolved> {
    let Some(raw_url) = get_raw_url(engine, file_path).await? else {
        return Err(missing_file_error(file_path));
    };

    let response = alist_send(
        engine,
        Req::get(raw_url)
            .text()
            .timeout(45_000)
            .header(
                "Accept",
                "application/x-bittorrent, application/octet-stream, */*",
            )
            .header("Cache-Control", "no-cache")
            .header("Connection", "close"),
    )
    .await?;
    let buffer = &response.body[..];
    assert_torrent_payload(buffer, &response.content_type(), "AList torrent download")?;

    let (info_hash, content_size) =
        super::super::runtime::blocking(move || torrent_metadata(&response.body)).await?;
    Ok(Resolved {
        magnet_link: magnet_for(&info_hash, title),
        info_hash,
        size_bytes: content_size,
    })
}

#[cfg(test)]
mod priority_tests {
    use super::*;
    use crate::engine::{credentials, fixture};

    #[tokio::test]
    async fn saves_share_matching_downloads_and_preempt_unrelated_size_checks() {
        let engine = fixture::engine().await;
        credentials::save(
            &engine,
            "alist",
            &json!({"host":"https://example.invalid/","username":"user","password":"fixture"}),
        )
        .await
        .unwrap();
        let st = state(&engine);
        let scope = credentials::alist_scope(&engine);
        let a = format!("{scope}:/a.torrent");
        let b = format!("{scope}:/b.torrent");
        // Keep every operation queued, without depending on network or timing.
        let slot = st.download_lock.lock().await;
        let mut size = Box::pin(resolve_priority(&engine, &a, "a", None, false));
        assert!(futures::poll!(size.as_mut()).is_pending());
        let signal = st
            .resolving
            .lock()
            .values()
            .next()
            .unwrap()
            .1
            .upgrade()
            .unwrap()
            .cancel
            .clone();
        let mut save = Box::pin(resolve_magnet(&engine, &a, "a", None));
        assert!(futures::poll!(save.as_mut()).is_pending());
        assert_eq!(st.resolving.lock().len(), 1);
        drop(size);
        assert!(!signal.aborted());
        drop(save);
        assert!(signal.aborted());
        assert!(st.resolving.lock().is_empty());

        let mut size = Box::pin(resolve_priority(&engine, &a, "a", None, false));
        assert!(futures::poll!(size.as_mut()).is_pending());
        let mut save = Box::pin(resolve_magnet(&engine, &b, "b", None));
        assert!(futures::poll!(save.as_mut()).is_pending());
        assert!(size.await.err().unwrap().code_is("ALIST_PREEMPTED"));
        drop(save);
        assert!(st.resolving.lock().is_empty());
        drop(slot);
        fixture::close(engine).await;
    }
}
