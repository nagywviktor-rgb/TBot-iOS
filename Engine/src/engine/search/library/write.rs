use super::{
    extract_info_hash_blocking, format_title_spacing, js_blocking, normalize_info_hash_blocking,
    sanitize_magnet_link, sanitize_release_year, sanitize_size_bytes, sorted_titles_json,
    title_year,
};
use crate::engine::db::{execute, query_rows};
use crate::engine::search::titles::clean_title_for_poster_lookup;
use crate::engine::search::util::{iso_now, js_string, number, truthy_opt, Row};
use crate::engine::Shared;
use crate::log::log;
use crate::re;
use parking_lot::Mutex;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::oneshot;

#[derive(Clone, Debug)]
pub struct Observed {
    pub source: String,
    pub info_hash: Option<String>,
    pub is_new: bool,
}

pub type ObservedFn = Arc<dyn Fn(&Row, &Observed) + Send + Sync>;
pub type CancelledFn = Arc<dyn Fn() -> bool + Send + Sync>;

pub struct LiveContext {
    pub(crate) checkpoints: Arc<Mutex<crate::engine::search::live::Checkpoints>>,
    pub source: String,
    pub affected_hashes: Mutex<HashSet<String>>,
    pub holding: Option<Arc<Mutex<Vec<Row>>>>,
    pub pending: Option<Arc<Mutex<Vec<Row>>>>,
    pub observed_at: String,
    pub source_started_at: Option<String>,
    pub is_cancelled: CancelledFn,
    pub on_observed: Option<ObservedFn>,
    pub on_partial: Arc<dyn Fn(&str) + Send + Sync>,
    pub on_storage: Arc<dyn Fn(Stats) + Send + Sync>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Alias {
    pub original_query: Option<String>,
    pub release_year: Option<Value>,
}

// A translated query is a search hint, never permanent evidence about a release.
tokio::task_local! {
    static LIVE: Arc<LiveContext>;
}

pub(crate) fn note_partial(reason: &str) {
    if let Some(ctx) = current_context().filter(|ctx| !(ctx.is_cancelled)()) {
        (ctx.on_partial)(reason);
    }
}

pub fn current_context() -> Option<Arc<LiveContext>> {
    LIVE.try_with(|c| c.clone()).ok()
}

pub async fn with_context<T>(
    context: Arc<LiveContext>,
    work: impl std::future::Future<Output = T>,
) -> T {
    LIVE.scope(context, work).await
}

#[derive(Default, Clone, Copy, Debug)]
pub struct Stats {
    pub inserted: usize,
    pub updated: usize,
    pub known: usize,
    pub rejected: usize,
    pub failed: usize,
}

struct Job {
    torrents: Vec<Row>,
    context: Option<Arc<LiveContext>>,
    reply: oneshot::Sender<Result<Stats, String>>,
}

#[derive(Default)]
struct Queue {
    state: Mutex<QueueState>,
    idle: tokio::sync::Notify,
}
#[derive(Default)]
struct QueueState {
    jobs: Vec<Job>,
    writing: bool,
    closing: bool,
}

#[cfg(test)]
pub async fn close(engine: &crate::engine::Engine) {
    let queue = engine.ext(Queue::default);
    queue.state.lock().closing = true;
    loop {
        let notified = queue.idle.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if !queue.state.lock().writing {
            return;
        }
        notified.await;
    }
}

struct WorkerGuard {
    queue: Arc<Queue>,
    completed: bool,
}
impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if !self.completed {
            let jobs = {
                let mut state = self.queue.state.lock();
                state.closing = true;
                state.writing = false;
                std::mem::take(&mut state.jobs)
            };
            for job in jobs {
                let _ = job.reply.send(Err(
                    "Database write worker stopped; outcome may be unknown".into(),
                ));
            }
            self.queue.idle.notify_waiters();
        }
    }
}

enum Effect {
    Observed(Row, Observed),
    Affected(String),
    Holding(Row),
    Pending(Row),
}

pub async fn save_torrents(engine: &Shared, torrents: Vec<Row>) -> Result<usize, String> {
    save_torrents_stats(engine, torrents)
        .await
        .map(|s| s.inserted)
}

pub async fn save_torrents_stats(engine: &Shared, torrents: Vec<Row>) -> Result<Stats, String> {
    if torrents.is_empty() {
        return Ok(Stats::default());
    }
    let context = current_context();
    if let Some(context) = &context {
        crate::engine::search::request_log::saved(
            &engine.diagnostics,
            &context.source,
            torrents.len(),
        );
    }
    let rows = torrents.len();
    let live = context.clone();
    let (reply, receive) = oneshot::channel();
    let queue = engine.ext(Queue::default);
    let start = {
        let mut state = queue.state.lock();
        if state.closing {
            drop(state);
            if let Some(ctx) = live {
                (ctx.on_storage)(Stats {
                    failed: rows,
                    ..Default::default()
                });
            }
            return Err("The local library is closing.".into());
        }
        state.jobs.push(Job {
            torrents,
            context,
            reply,
        });
        if state.writing {
            false
        } else {
            state.writing = true;
            true
        }
    };
    if start {
        kick(engine.clone(), queue);
    }
    let result = receive.await.map_err(|_| "Database is closing".to_string());
    let result = result.and_then(|saved| saved);
    if let Some(ctx) = live.filter(|c| !(c.is_cancelled)()) {
        (ctx.on_storage)(result.as_ref().copied().unwrap_or(Stats {
            failed: rows,
            ..Default::default()
        }));
    }
    result.and_then(|stats| {
        if stats.failed > 0 {
            Err(format!(
                "Local storage failed for {} result(s).",
                stats.failed
            ))
        } else {
            Ok(stats)
        }
    })
}

const DRAIN_ROW_BUDGET: usize = 500;

fn kick(engine: Shared, queue: Arc<Queue>) {
    tokio::spawn(async move {
        let mut guard = WorkerGuard {
            queue: queue.clone(),
            completed: false,
        };
        loop {
            let jobs = {
                let mut state = queue.state.lock();
                if state.jobs.is_empty() {
                    state.writing = false;
                    guard.completed = true;
                    queue.idle.notify_waiters();
                    return;
                }
                let (mut take, mut rows) = (0, 0);
                for job in &state.jobs {
                    if take > 0 && rows + job.torrents.len() > DRAIN_ROW_BUDGET {
                        break;
                    }
                    rows += job.torrents.len();
                    take += 1;
                }
                state.jobs.drain(..take).collect::<Vec<_>>()
            };
            process(&engine, jobs).await;
        }
    });
}

struct Outcome {
    result: Result<(Stats, Vec<Effect>), String>,
}

async fn process(engine: &Shared, jobs: Vec<Job>) {
    let mut live = Vec::new();
    for job in jobs {
        if job.context.as_ref().is_some_and(|c| (c.is_cancelled)()) {
            let _ = job.reply.send(Err("Crawl task cancelled".into()));
        } else {
            live.push(job);
        }
    }
    if live.is_empty() {
        return;
    }
    let inputs: Vec<(Vec<Row>, Option<Arc<LiveContext>>)> = live
        .iter_mut()
        .map(|j| (std::mem::take(&mut j.torrents), j.context.clone()))
        .collect();
    let result = engine
        .db
        .write(move |connection| {
            // A cancelled job must not roll back another source's committed rows.
            let mut outcomes = Vec::with_capacity(inputs.len());
            for (torrents, context) in &inputs {
                // The outermost savepoint commits the job atomically.
                outcomes.push(Outcome {
                    result: write_batch(connection, torrents, context.as_ref()),
                });
            }
            Ok(outcomes)
        })
        .await;
    match result {
        Ok(outcomes) => {
            for (job, outcome) in live.into_iter().zip(outcomes) {
                match outcome.result {
                    Ok((stats, effects)) => {
                        if let Some(context) = &job.context {
                            if (context.is_cancelled)() {
                                let _ = job.reply.send(Err("Crawl task cancelled".into()));
                                continue;
                            }
                            apply_effects(context, effects);
                        }
                        let _ = job.reply.send(Ok(stats));
                    }
                    Err(message) => {
                        let _ = job.reply.send(Err(message));
                    }
                }
            }
        }
        Err(message) => {
            log(format!("Failed to save batch of torrents: {message}"));
            for job in live {
                let _ = job.reply.send(Err(message.clone()));
            }
        }
    }
}

fn apply_effects(context: &LiveContext, effects: Vec<Effect>) {
    for effect in effects {
        match effect {
            Effect::Observed(row, observed) => {
                if let Some(callback) = &context.on_observed {
                    callback(&row, &observed);
                }
            }
            Effect::Affected(hash) => {
                context.affected_hashes.lock().insert(hash);
            }
            Effect::Holding(row) => {
                if let Some(holding) = &context.holding {
                    holding.lock().push(row);
                }
            }
            Effect::Pending(row) => {
                if let Some(pending) = &context.pending {
                    pending.lock().push(row);
                }
            }
        }
    }
}

fn write_batch(
    connection: &Connection,
    torrents: &[Row],
    context: Option<&Arc<LiveContext>>,
) -> Result<(Stats, Vec<Effect>), String> {
    let cancelled = || context.is_some_and(|c| (c.is_cancelled)());
    let run = |sql: &str| connection.execute_batch(sql).map_err(|e| e.to_string());
    run("SAVEPOINT torrent_batch")?;
    let result = (|| -> Result<(Stats, Vec<Effect>), String> {
        if cancelled() {
            return Err("Crawl task cancelled".into());
        }
        let mut stats = Stats::default();
        let mut effects = Vec::new();
        for raw in torrents {
            if cancelled() {
                return Err("Crawl task cancelled".into());
            }
            run("SAVEPOINT torrent_row")?;
            match write_row(connection, raw, context) {
                Ok((counted, inserted, mut row_effects)) => {
                    run("RELEASE SAVEPOINT torrent_row")?;
                    effects.append(&mut row_effects);
                    if !inserted {
                        stats.known += 1;
                    }
                    if counted {
                        if inserted {
                            stats.inserted += 1
                        } else {
                            stats.updated += 1
                        }
                    }
                }
                Err(error) => {
                    if run("ROLLBACK TO SAVEPOINT torrent_row")
                        .and_then(|_| run("RELEASE SAVEPOINT torrent_row"))
                        .is_err()
                    {
                        return Err(error);
                    }
                    if error.starts_with("unusable magnet_link") {
                        stats.rejected += 1;
                    } else {
                        stats.failed += 1;
                    }
                }
            }
        }
        if cancelled() {
            return Err("Crawl task cancelled".into());
        }
        Ok((stats, effects))
    })();
    match result {
        Ok(done) => {
            if let Err(error) = run("RELEASE SAVEPOINT torrent_batch") {
                let _ = run("ROLLBACK TO SAVEPOINT torrent_batch");
                let _ = run("RELEASE SAVEPOINT torrent_batch");
                return Err(error);
            }
            Ok(done)
        }
        Err(error) => {
            let _ = run("ROLLBACK TO SAVEPOINT torrent_batch");
            let _ = run("RELEASE SAVEPOINT torrent_batch");
            log(format!("Failed to save batch of torrents: {error}"));
            Err(error)
        }
    }
}

fn detect_seasons(text: &str) -> Vec<i64> {
    let mut seasons: Vec<i64> = Vec::new();
    let lower = text.to_lowercase();
    let mut push = |v: i64| {
        if v > 0 && v < 100 && !seasons.contains(&v) {
            seasons.push(v);
        }
    };

    for m in re!(r"(?:(?-u:\b)|[._\s-])s([0-9]+)(?:(?-u:\b)|e[0-9]+|[._\s-])").captures_iter(&lower)
    {
        if let Some(v) = m.get(1).and_then(|g| g.as_str().parse().ok()) {
            push(v);
        }
    }
    for m in re!(r"(?-u:\b)season\s*([0-9]+)(?-u:\b)").captures_iter(&lower) {
        if let Ok(v) = m[1].parse() {
            push(v);
        }
    }
    let digit = |c: char| {
        "一二三四五六七八九十"
            .chars()
            .position(|d| d == c)
            .map(|p| p as i64 + 1)
    };
    for m in re!(r"第([0-9一二三四五六七八九十]+)季").captures_iter(&lower) {
        let s = &m[1];
        let chars: Vec<char> = s.chars().collect();
        let value = if let Ok(n) = s.parse::<i64>() {
            Some(n)
        } else if s == "十" {
            Some(10)
        } else if chars[0] == '十' {
            Some(10 + chars.get(1).and_then(|c| digit(*c)).unwrap_or(0))
        } else if chars[chars.len() - 1] == '十' {
            Some(digit(chars[0]).unwrap_or(0) * 10)
        } else if chars.len() == 3 && chars[1] == '十' {
            Some(digit(chars[0]).unwrap_or(0) * 10 + digit(chars[2]).unwrap_or(0))
        } else if chars.len() == 1 {
            digit(chars[0])
        } else {
            None
        };
        if let Some(v) = value {
            push(v);
        }
    }
    seasons
}

fn year_within_tolerance(candidate: f64, requested: i64) -> bool {
    (candidate - requested as f64).abs() <= 1.0
}

pub(crate) fn apply_alias(torrent: &mut Row, alias: &Alias) {
    if alias.release_year.is_none() || sanitize_release_year(torrent.get("release_year")).is_some()
    {
        return;
    }
    let original = alias
        .original_query
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    if original.is_empty() || !re!(r"[a-zA-Z]").is_match(&original) {
        return;
    }
    let title = torrent
        .get("title")
        .map(|v| js_string(Some(v)))
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() || title.to_lowercase().contains(&original.to_lowercase()) {
        return;
    }
    let release_year = sanitize_release_year(alias.release_year.as_ref());
    if let Some(year) = release_year {
        let title_years: Vec<i64> = re!(r"(?-u:\b)(19[0-9]{2}|20[0-9]{2})(?-u:\b)")
            .captures_iter(&title)
            .filter_map(|c| c[1].parse().ok())
            .collect();
        if truthy_opt(torrent.get("release_year"))
            && !year_within_tolerance(number(torrent.get("release_year")), year)
        {
            return;
        }
        if !title_years.is_empty()
            && !title_years
                .iter()
                .any(|y| year_within_tolerance(*y as f64, year))
        {
            return;
        }
    }
    let query_seasons = detect_seasons(&original);
    let torrent_seasons = detect_seasons(&title);
    if !query_seasons.is_empty()
        && !torrent_seasons.is_empty()
        && !query_seasons.iter().any(|s| torrent_seasons.contains(s))
    {
        return;
    }
    if let Some(year) = release_year {
        torrent.insert("release_year".into(), json!(year));
    }
}

fn get_one(connection: &Connection, sql: &str, params: &[Value]) -> Result<Option<Row>, String> {
    Ok(query_rows(connection, sql, params)
        .map_err(|e| e.to_string())?
        .into_iter()
        .next())
}

fn exec(connection: &Connection, sql: &str, params: &[Value]) -> Result<(i64, usize), String> {
    execute(connection, sql, params).map_err(|e| e.to_string())
}

fn js(path: &str, args: Value) -> Result<Value, String> {
    js_blocking(path, args).map_err(|e| e.to_string())
}

fn str_of(row: &Row, key: &str) -> String {
    match row.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(v) => js_string(Some(v)),
    }
}

fn same_115_share_file(a: &str, b: &str) -> bool {
    matches!((Share115::parse(a), Share115::parse(b)), (Some(x), Some(y)) if x.same_file(&y))
}

struct Share115<'a> {
    prefix: &'a str,
    code: &'a str,
    fid: Option<&'a str>,
}

impl<'a> Share115<'a> {
    fn parse(link: &'a str) -> Option<Self> {
        let link = link.trim();
        let code = re!(
            r"(?i)^https?://(?:[a-z0-9-]+\.)*115(?:cdn)?\.com/s/([a-z0-9]{5,32})(?:[^a-z0-9]|$)"
        )
        .captures(link)?
        .get(1)?;
        let fid = re!(r"[?&]fid=([^&#]+)")
            .captures(link)
            .and_then(|caps| caps.get(1))
            .map(|m| m.as_str());
        Some(Share115 {
            prefix: &link[..code.start()],
            code: code.as_str(),
            fid,
        })
    }

    fn same_file(&self, other: &Share115) -> bool {
        self.code == other.code && self.fid == other.fid
    }
}

const SHARE_115_PREFIXES: [&str; 8] = [
    "https://115.com/s/",
    "https://115cdn.com/s/",
    "http://115.com/s/",
    "http://115cdn.com/s/",
    "https://www.115.com/s/",
    "https://www.115cdn.com/s/",
    "http://www.115.com/s/",
    "http://www.115cdn.com/s/",
];

const SHARE_115_RANGE: &str =
    "SELECT id, magnet_link FROM torrents WHERE magnet_link >= ? AND magnet_link < ?";

fn find_115_share_file(connection: &Connection, link: &str) -> Result<Option<Row>, String> {
    let Some(wanted) = Share115::parse(link) else {
        return Ok(None);
    };
    let mut prefixes = SHARE_115_PREFIXES.to_vec();
    if !prefixes.contains(&wanted.prefix) {
        prefixes.push(wanted.prefix);
    }
    let mut oldest: Option<i64> = None;
    let mut read = || -> rusqlite::Result<()> {
        let mut statement = connection.prepare_cached(SHARE_115_RANGE)?;
        for prefix in &prefixes {
            let start = format!("{prefix}{}", wanted.code);
            let end = format!("{start}\u{10FFFF}");
            let mut rows = statement.query(rusqlite::params![start, end])?;
            while let Some(row) = rows.next()? {
                let stored: String = row.get(1)?;
                if Share115::parse(&stored).is_some_and(|share| share.same_file(&wanted)) {
                    let id: i64 = row.get(0)?;
                    oldest = Some(oldest.map_or(id, |current| current.min(id)));
                }
            }
        }
        Ok(())
    };
    read().map_err(|e| e.to_string())?;
    match oldest {
        Some(id) => get_one(
            connection,
            "SELECT * FROM torrents WHERE id = ?",
            &[json!(id)],
        ),
        None => Ok(None),
    }
}

fn split_sources(value: &str) -> Vec<String> {
    value.split(',').map(|s| s.trim().to_string()).collect()
}

fn has_cjk_kana(s: &str) -> bool {
    re!(r"[一-鿿぀-ヿ]").is_match(s)
}

fn has_latin(s: &str) -> bool {
    re!(r"[a-zA-Z]").is_match(s)
}

fn latin_tokens(s: &str) -> Vec<String> {
    re!(r"(?-u:\b)[a-zA-Z][a-zA-Z0-9-]{2,}(?-u:\b)")
        .find_iter(s)
        .map(|m| m.as_str().to_string())
        .collect()
}

fn write_row(
    connection: &Connection,
    raw: &Row,
    context: Option<&Arc<LiveContext>>,
) -> Result<(bool, bool, Vec<Effect>), String> {
    let aliased = raw;
    let raw_link = match aliased.get("magnet_link") {
        None | Some(Value::Null) => String::new(),
        Some(v) => js_string(Some(v)),
    }
    .trim()
    .to_string();
    let magnet_link = sanitize_magnet_link(Some(&json!(raw_link)));
    if !raw_link.is_empty() && magnet_link.is_none() {
        let scheme: String = raw_link
            .split(':')
            .next()
            .unwrap_or("")
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(16)
            .collect();
        return Err(format!(
            "unusable magnet_link (scheme \"{scheme}\", {} characters)",
            raw_link.chars().count()
        ));
    }
    let raw_size = number(aliased.get("size_bytes"));
    let size_bytes = sanitize_size_bytes(raw_size);
    let size_rejected = size_bytes == 0 && raw_size.is_finite() && raw_size > 0.0;
    let mut torrent = aliased.clone();
    torrent.insert(
        "magnet_link".into(),
        magnet_link
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    torrent.insert("size_bytes".into(), json!(size_bytes));
    if size_rejected {
        torrent.insert("size_text".into(), json!("Unknown"));
    }
    torrent.insert(
        "release_year".into(),
        json!(sanitize_release_year(aliased.get("release_year"))),
    );
    let link = magnet_link.clone().unwrap_or_default();
    let info_hash = match extract_info_hash_blocking(&link).map_err(|e| e.to_string())? {
        Some(hash) => Some(hash),
        None => {
            normalize_info_hash_blocking(torrent.get("info_hash")).map_err(|e| e.to_string())?
        }
    };

    let mut effects = Vec::new();
    let mut row_was_insert = false;
    let mut row_counted = false;
    let mut observed_sources: Vec<String> = Vec::new();
    if let Some(ctx) = context {
        if ctx.on_observed.is_some() {
            let joined = {
                let s = str_of(&torrent, "source");
                if s.is_empty() {
                    if ctx.source.is_empty() {
                        "Unknown".to_string()
                    } else {
                        ctx.source.clone()
                    }
                } else {
                    s
                }
            };
            observed_sources = joined
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if observed_sources.is_empty() {
                observed_sources = vec![if ctx.source.is_empty() {
                    "Unknown".into()
                } else {
                    ctx.source.clone()
                }];
            }
        }
    }
    let mut holding: Option<Row> = None;
    if let (Some(ctx), Some(hash)) = (context, &info_hash) {
        if ctx.holding.is_some() {
            let mut entry = torrent.clone();
            entry.insert("info_hash".into(), json!(hash));
            let source = str_of(&torrent, "source");
            entry.insert(
                "source".into(),
                json!(if !source.is_empty() {
                    source
                } else if !ctx.source.is_empty() {
                    ctx.source.clone()
                } else {
                    "Unknown".into()
                }),
            );
            entry.insert(
                "observed_at".into(),
                json!(if ctx.observed_at.is_empty() {
                    iso_now()
                } else {
                    ctx.observed_at.clone()
                }),
            );
            entry.insert(
                "source_task_started_at".into(),
                json!(ctx.source_started_at),
            );
            holding = Some(entry);
        }
    }

    let alist_path = str_of(&torrent, "alist_path");
    let mut existing: Option<Row> = None;
    if !alist_path.is_empty() {
        existing = get_one(
            connection,
            "SELECT * FROM torrents WHERE alist_path = ? OR magnet_link = ?",
            &[json!(alist_path), json!(alist_path)],
        )?;
        if let Some(found) = &existing {
            let a = js("release-identity.torrentKeys", json!([found]))?;
            let b = js("release-identity.torrentKeys", json!([torrent]))?;
            let non_empty = |v: &Value| v.as_array().is_some_and(|a| !a.is_empty());
            if non_empty(&a)
                && non_empty(&b)
                && !super::super::util::truthy(&js(
                    "release-identity.sameRelease",
                    json!([found, torrent]),
                )?)
            {
                existing = None;
            }
        }
    }
    if existing.is_none() {
        if let Some(hash) = &info_hash {
            existing = get_one(
                connection,
                "SELECT * FROM torrents WHERE info_hash = ?",
                &[json!(hash)],
            )?;
        }
        if existing.is_none() && !link.is_empty() {
            existing = get_one(
                connection,
                "SELECT * FROM torrents WHERE magnet_link = ?",
                &[json!(link)],
            )?;
        }
    }

    let mut found_by_share = false;
    if existing.is_none() {
        existing = find_115_share_file(connection, &link)?;
        found_by_share = existing.is_some();
    }

    let final_id: Option<Value>;
    let stored_link: String;
    if let Some(mut existing) = existing {
        let existing_link = str_of(&existing, "magnet_link");
        let is_pending = super::is_pending_link(&existing_link);
        let incoming_is_real = link
            .as_bytes()
            .get(..7)
            .is_some_and(|head| head.eq_ignore_ascii_case(b"magnet:"));
        let should_promote = is_pending && incoming_is_real;

        if let Some(hash) = &info_hash {
            if !should_promote && !truthy_opt(existing.get("info_hash")) {
                exec(
                    connection,
                    "UPDATE torrents SET info_hash = ? WHERE id = ?",
                    &[json!(hash), existing["id"].clone()],
                )?;
                existing.insert("info_hash".into(), json!(hash));
            }
            if super::has_pending_prefix(&link) && str_of(&existing, "magnet_link") != link {
                let duplicates = query_rows(connection, "SELECT * FROM torrents WHERE magnet_link = ? AND (info_hash IS NULL OR info_hash = ?) AND id != ?", &[json!(link), json!(""), existing["id"].clone()]).map_err(|e|e.to_string())?;
                for pending in duplicates {
                    existing = super::links::merge_cached_rows(connection, &existing, &pending)
                        .map_err(|e| e.to_string())?;
                    row_counted = true;
                }
            }
        }

        if should_promote {
            let hash = info_hash.clone().map(Value::String).unwrap_or(Value::Null);
            let dup_real = get_one(
                connection,
                "SELECT * FROM torrents WHERE info_hash = ? AND id != ?",
                &[hash.clone(), existing["id"].clone()],
            )?;
            let path_for_real = if !alist_path.is_empty() {
                json!(alist_path)
            } else if str_of(&existing, "magnet_link").starts_with('/') {
                existing["magnet_link"].clone()
            } else {
                existing.get("alist_path").cloned().unwrap_or(Value::Null)
            };
            if let Some(dup) = dup_real {
                let survivor = super::links::merge_cached_rows(connection, &dup, &existing)
                    .map_err(|e| e.to_string())?;
                exec(
                    connection,
                    "UPDATE torrents SET alist_path = COALESCE(alist_path, ?) WHERE id = ?",
                    &[path_for_real.clone(), dup["id"].clone()],
                )?;

                let dup_path = dup
                    .get("alist_path")
                    .cloned()
                    .filter(super::super::util::truthy)
                    .unwrap_or(path_for_real);
                existing = survivor;
                existing.insert("magnet_link".into(), json!(link));
                existing.insert("info_hash".into(), hash);
                existing.insert("alist_path".into(), dup_path);
                row_counted = true;
            } else {
                exec(connection, "UPDATE torrents SET magnet_link = ?, info_hash = ?, alist_path = COALESCE(alist_path, ?) WHERE id = ?", &[json!(link), hash.clone(), path_for_real.clone(), existing["id"].clone()])?;
                existing.insert("magnet_link".into(), json!(link));
                existing.insert("info_hash".into(), hash);
                existing.insert("alist_path".into(), path_for_real);
            }
        }

        let current_link = str_of(&existing, "magnet_link");
        let same_identity = info_hash
            .as_deref()
            .is_some_and(|h| h.eq_ignore_ascii_case(&str_of(&existing, "info_hash")));
        if !should_promote
            && same_identity
            && link != current_link
            && same_115_share_file(&current_link, &link)
        {
            exec(
                connection,
                "UPDATE torrents SET magnet_link = ? WHERE id = ?",
                &[json!(link), existing["id"].clone()],
            )?;
            existing.insert("magnet_link".into(), json!(link));
        } else if !should_promote && found_by_share && link != current_link {
            let hash = info_hash
                .clone()
                .map(Value::String)
                .unwrap_or_else(|| existing.get("info_hash").cloned().unwrap_or(Value::Null));
            exec(
                connection,
                "UPDATE torrents SET magnet_link = ?, info_hash = ? WHERE id = ?",
                &[json!(link), hash.clone(), existing["id"].clone()],
            )?;
            existing.insert("magnet_link".into(), json!(link));
            existing.insert("info_hash".into(), hash);
        }

        let save_alt = |existing: &Row, alt_link: &str, hash: Option<&str>, source: &str| {
            if alt_link.is_empty() || alt_link == str_of(existing, "magnet_link") {
                return;
            }
            let result = exec(
                connection,
                "INSERT OR IGNORE INTO torrent_alt_magnets (torrent_id, magnet_link, info_hash, source)
                 SELECT ?, ?, ?, ?
                 WHERE NOT EXISTS (SELECT 1 FROM torrent_alt_magnets WHERE torrent_id = ? AND magnet_link = ?)",
                &[existing["id"].clone(), json!(alt_link), hash.map(|h| json!(h.to_lowercase())).unwrap_or(Value::Null), json!(source), existing["id"].clone(), json!(alt_link)],
            );
            if let Err(error) = result {
                log(format!(
                    "[DB] Failed to preserve alt magnet for torrent {}: {error}",
                    js_string(existing.get("id"))
                ));
            }
        };
        let incoming_is_pending = super::has_pending_prefix(&link);
        let existing_hash = str_of(&existing, "info_hash");
        if !should_promote
            && incoming_is_real
            && info_hash.is_some()
            && !existing_hash.is_empty()
            && info_hash.as_deref().map(str::to_lowercase) != Some(existing_hash.to_lowercase())
        {
            save_alt(
                &existing,
                &link,
                info_hash.as_deref(),
                &str_of(&torrent, "source"),
            );
        } else if incoming_is_pending {
            let incoming_path = if link
                .as_bytes()
                .get(..14)
                .is_some_and(|head| head.eq_ignore_ascii_case(b"pending:alist:"))
            {
                link[14..].to_string()
            } else {
                alist_path.clone()
            };
            let same_path = !incoming_path.is_empty()
                && !str_of(&existing, "alist_path").is_empty()
                && incoming_path == str_of(&existing, "alist_path");
            if !same_path {
                save_alt(
                    &existing,
                    &link,
                    info_hash.as_deref(),
                    &str_of(&torrent, "source"),
                );
            }
        }

        let existing_source_value = existing.get("source").cloned().unwrap_or(Value::Null);
        let existing_sources = split_sources(&str_of(&existing, "source"));

        let current_115_file = existing_sources.len() == 1
            && existing_sources[0] == "115API"
            && str_of(&torrent, "source") == "115API"
            && re!(r"[?&]fid=[^&#]+").is_match(&link)
            && same_115_share_file(&existing_link, &link);
        let mut incoming: Vec<String> = Vec::new();
        for s in split_sources(&str_of(&torrent, "source")) {
            if !s.is_empty() && !incoming.contains(&s) {
                incoming.push(s);
            }
        }
        let added: Vec<String> = incoming
            .into_iter()
            .filter(|s| !existing_sources.contains(s))
            .collect();
        let merged_source = if !added.is_empty() {
            json!(existing_sources
                .iter()
                .chain(added.iter())
                .filter(|s| !s.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(","))
        } else {
            existing_source_value.clone()
        };
        let source_changed = merged_source != existing_source_value;
        let or0 = |v: Option<&Value>| {
            let n = number(v);
            if n.is_nan() || !truthy_opt(v) {
                0.0
            } else {
                n
            }
        };
        let merged_seeders = or0(existing.get("seeders")).max(or0(torrent.get("seeders")));
        let merged_leechers = or0(existing.get("leechers")).max(or0(torrent.get("leechers")));

        let existing_title = str_of(&existing, "title");
        let new_title = format_title_spacing(str_of(&torrent, "title").trim());
        let is_generic = |s: &str| {
            re!(r"(?i)^(torrent|unknown|untitled)$").is_match(s.trim())
                || re!(r"(?i)\s/\sTorrent$").is_match(s)
        };
        let missing_latin_alias = |incoming: &str, existing: &str| {
            if !re!(r"[\u{4e00}-\u{9fff}]").is_match(incoming) {
                return false;
            }
            let lower = existing.to_lowercase();
            latin_tokens(incoming)
                .iter()
                .any(|t| !lower.contains(&t.to_lowercase()))
        };
        let missing_important = |incoming: &str, existing: &str| {
            const IGNORE: &[&str] = &[
                "www", "com", "org", "net", "uindex", "ru", "proper", "repack", "internal",
                "limited", "extended", "web", "webrip", "webdl", "bluray", "hdrip", "hdtv", "imax",
                "dual", "multi", "mult", "x264", "x265", "h264", "h265", "hevc", "aac", "ac3",
                "eac3", "ddp", "atmos", "hdr", "sdr", "dovi", "dv",
            ];
            let lower = existing.to_lowercase();
            latin_tokens(incoming)
                .into_iter()
                .take(8)
                .map(|t| t.to_lowercase())
                .filter(|t| !IGNORE.contains(&t.as_str()) && !re!(r"^[0-9]+p?$").is_match(t))
                .any(|t| !lower.contains(&t))
        };
        let mut final_title = existing_title.clone();
        let mut title_changed = false;
        if !new_title.is_empty() && new_title != existing_title {
            if current_115_file
                || (is_generic(&existing_title) && new_title.chars().count() > 3)
                || (has_cjk_kana(&new_title)
                    && !has_cjk_kana(&existing_title)
                    && new_title
                        .to_lowercase()
                        .contains(&existing_title.to_lowercase()))
                || (has_latin(&new_title)
                    && has_latin(&existing_title)
                    && missing_important(&new_title, &existing_title)
                    && !missing_important(&existing_title, &new_title))
            {
                final_title = new_title.clone();
                title_changed = true;
            } else if missing_latin_alias(&new_title, &existing_title) {
                final_title = if new_title
                    .to_lowercase()
                    .contains(&existing_title.to_lowercase())
                {
                    new_title.clone()
                } else {
                    format!("{new_title} / {existing_title}")
                };
                title_changed = true;
            } else if has_cjk_kana(&new_title) && !has_cjk_kana(&existing_title) {
                final_title = format!("{new_title} / {existing_title}");
                title_changed = true;
            } else if has_latin(&new_title) && !has_latin(&existing_title) {
                final_title = format!("{existing_title} / {new_title}");
                title_changed = true;
            }
        }
        let final_clean = if title_changed {
            clean_title_for_poster_lookup(&final_title)
        } else {
            str_of(&existing, "clean_title")
        };
        let title_aliases = sorted_titles_json(&js(
            "release-identity.titlesOf",
            json!([existing, torrent, { "title": final_title }]),
        )?);
        let torrent_size = number(torrent.get("size_bytes"));
        let should_update_size = torrent_size > 0.0
            && !(number(existing.get("size_bytes")) != 0.0
                && truthy_opt(existing.get("size_bytes")));

        let mut updates: Vec<&str> = Vec::new();
        let mut values: Vec<Value> = Vec::new();
        let merged_meta = js(
            "result-activity.mergeMeta",
            json!([
                existing
                    .get("resource_meta")
                    .cloned()
                    .unwrap_or(Value::Null),
                torrent.get("resource_meta").cloned().unwrap_or(Value::Null)
            ]),
        )?;
        if let Some(meta) = merged_meta.as_str() {
            if Some(meta) != existing.get("resource_meta").and_then(Value::as_str) {
                updates.push("resource_meta = ?");
                values.push(json!(meta));
            }
        }
        if Some(title_aliases.as_str()) != existing.get("title_aliases").and_then(Value::as_str) {
            updates.push("title_aliases = ?");
            values.push(json!(title_aliases));
        }
        let differs = |n: f64, v: Option<&Value>| match v.and_then(Value::as_f64) {
            Some(existing) => existing != n,
            None => true,
        };
        if differs(merged_seeders, existing.get("seeders")) {
            updates.push("seeders = ?");
            values.push(super::super::util::json_num(merged_seeders));
        }
        if differs(merged_leechers, existing.get("leechers")) {
            updates.push("leechers = ?");
            values.push(super::super::util::json_num(merged_leechers));
        }
        if source_changed {
            updates.push("source = ?");
            values.push(merged_source.clone());
        }

        let incoming_category = str_of(&torrent, "category");
        let qqsheet_owned = existing_sources.len() == 1
            && existing_sources[0] == "QQSheet"
            && str_of(&torrent, "source") == "QQSheet";
        if (qqsheet_owned || current_115_file)
            && !incoming_category.is_empty()
            && incoming_category != str_of(&existing, "category")
        {
            updates.push("category = ?");
            values.push(json!(incoming_category));
        }
        if title_changed {
            updates.push("title = ?");
            updates.push("clean_title = ?");
            values.push(json!(final_title));
            values.push(json!(final_clean));
        }
        if should_update_size {
            updates.push("size_bytes = ?");
            updates.push("size_text = ?");
            values.push(torrent["size_bytes"].clone());
            let text = str_of(&torrent, "size_text");
            values.push(json!(if text.is_empty() {
                "Unknown".to_string()
            } else {
                text
            }));
        }
        if !updates.is_empty() {
            values.push(existing["id"].clone());
            exec(
                connection,
                &format!("UPDATE torrents SET {} WHERE id = ?", updates.join(", ")),
                &values,
            )?;
        }
        if source_changed || title_changed || should_update_size {
            row_counted = true;
        }
        final_id = existing.get("id").cloned();
        stored_link = str_of(&existing, "magnet_link");
    } else {
        let formatted = format_title_spacing(&str_of(&torrent, "title"));
        let clean = clean_title_for_poster_lookup(&formatted);
        let pick = |key: &str, fallback: Value| {
            torrent
                .get(key)
                .cloned()
                .filter(super::super::util::truthy)
                .unwrap_or(fallback)
        };
        let aliases = sorted_titles_json(&js(
            "release-identity.titlesOf",
            json!([{ "title": formatted }, torrent]),
        )?);
        let (id, _) = exec(
            connection,
            "
            INSERT INTO torrents (title, clean_title, info_hash, magnet_link, alist_path, size_bytes, size_text, seeders, leechers, category, source, published_date, bitrate_kbps, release_year, title_aliases, resource_meta)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
          ",
            &[
                json!(formatted),
                json!(clean),
                json!(info_hash),
                torrent.get("magnet_link").cloned().unwrap_or(Value::Null),
                pick("alist_path", Value::Null),
                pick("size_bytes", json!(0)),
                pick("size_text", json!("Unknown")),
                pick("seeders", json!(0)),
                pick("leechers", json!(0)),
                pick("category", json!("General")),
                torrent.get("source").cloned().unwrap_or(Value::Null),
                pick("published_date", Value::Null),
                pick("bitrate_kbps", Value::Null),
                pick("release_year", json!(sanitize_release_year(title_year(&formatted).map(|y| json!(y)).as_ref()))),
                json!(aliases),
                pick("resource_meta", Value::Null),
            ],
        )?;
        final_id = Some(json!(id));
        stored_link = link.clone();
        row_was_insert = true;
        row_counted = true;
    }

    if let (Some(ctx), Some(id)) = (
        context,
        final_id
            .as_ref()
            .filter(|id| super::super::util::truthy(id)),
    ) {
        if ctx.pending.is_some() && info_hash.is_none() && super::has_pending_prefix(&link) {
            let mut entry = torrent.clone();
            let source = str_of(&torrent, "source");
            entry.insert("id".into(), id.clone());
            entry.insert("magnet_link".into(), json!(stored_link));
            entry.insert(
                "source".into(),
                json!(if !source.is_empty() {
                    source
                } else if !ctx.source.is_empty() {
                    ctx.source.clone()
                } else {
                    "Unknown".into()
                }),
            );
            effects.push(Effect::Pending(entry));
        }
    }
    if let Some(ctx) = context {
        if ctx.on_observed.is_some() {
            for source in &observed_sources {
                effects.push(Effect::Observed(
                    torrent.clone(),
                    Observed {
                        source: source.clone(),
                        info_hash: info_hash.clone(),
                        is_new: row_was_insert,
                    },
                ));
            }
        }
        if let Some(hash) = &info_hash {
            effects.push(Effect::Affected(hash.clone()));
        }
    }
    if let Some(mut entry) = holding {
        if let Some(id) = final_id.filter(super::super::util::truthy) {
            entry.insert("id".into(), id);
            effects.push(Effect::Holding(entry));
        }
    }
    Ok((row_counted, row_was_insert, effects))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inferred_year_is_scoped_and_checked_against_conflicts() {
        let alias = Alias {
            original_query: Some("Example S01".into()),
            release_year: Some(json!(2026)),
        };
        for (title, expected) in [
            ("示例 S01", true),
            ("示例 S02", false),
            ("示例 1990", false),
            ("Example S01", false),
        ] {
            let mut row = json!({"title":title}).as_object().unwrap().clone();
            apply_alias(&mut row, &alias);
            assert_eq!(row.contains_key("release_year"), expected, "{title}");
        }
    }

    #[tokio::test]
    async fn storage_failure_keeps_committed_rows_and_reports_each_outcome() {
        use crate::engine::fixture;
        let engine = fixture::engine().await;
        engine.db.run("CREATE TRIGGER reject_bad BEFORE INSERT ON torrents WHEN NEW.title LIKE 'Bad%' BEGIN SELECT RAISE(ABORT,'injected full storage'); END",vec![]).await.unwrap();
        let rows = |prefix: &str| {
            [format!("{prefix} 1"),"Bad 2".to_owned()].into_iter().enumerate().map(|(i,title)|
            json!({"title":title,"source":"fixture","magnet_link":format!("magnet:?xt=urn:btih:{:040x}",i+1)}).as_object().unwrap().clone()).collect::<Vec<_>>()
        };
        let stats = Arc::new(Mutex::new(vec![]));
        let seen = stats.clone();
        let ctx = Arc::new(LiveContext {
            checkpoints: Arc::default(),
            source: "fixture".into(),
            affected_hashes: Default::default(),
            holding: None,
            pending: None,
            observed_at: String::new(),
            source_started_at: None,
            is_cancelled: Arc::new(|| false),
            on_observed: None,
            on_partial: Arc::new(|_| {}),
            on_storage: Arc::new(move |s| seen.lock().push(s)),
        });
        for prefix in ["Bad", "Good", "Good"] {
            assert!(
                with_context(ctx.clone(), save_torrents(&engine, rows(prefix)))
                    .await
                    .is_err()
            );
        }
        let reports = stats.lock().clone();
        assert_eq!(reports[0].failed, 2);
        assert_eq!((reports[1].failed, reports[1].inserted), (1, 1));
        assert_eq!((reports[2].failed, reports[2].known), (1, 1));
        assert_eq!(
            engine
                .db
                .all("SELECT id FROM torrents", vec![])
                .await
                .unwrap()
                .len(),
            1
        );
        fixture::close(engine).await;
    }
}
