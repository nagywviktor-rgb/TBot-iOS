use super::runtime::{cancellation, AdapterOpts, OnRows, RowFilter};
use super::{indexers, watchsomuch};
use crate::engine::search::library::write::save_torrents;
use crate::engine::search::task::{current_signal, CrawlError, CrawlResult, Signal};
use crate::engine::search::util::{js_string, json_num, nfkc, number_or_zero, squash, truthy, Row};
use crate::engine::search::{Log, ReportFn};
use crate::engine::shared;
use crate::engine::Shared;
use futures::FutureExt;
use futures::{stream, StreamExt};
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

fn search_keywords(keywords: &[String], identity: Option<&Value>) -> Vec<String> {
    let mut all: Vec<String> = keywords.to_vec();
    if let Some(aliases) = identity
        .and_then(|i| i.get("searchAliases"))
        .and_then(Value::as_array)
    {
        all.extend(
            aliases
                .iter()
                .map(|v| js_string(Some(v).filter(|v| truthy(v)))),
        );
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for value in all {
        let value = crate::re!(r"\s*\((?:19|20)[0-9]{2}\)\s*$")
            .replace(&value, "")
            .replace(':', " ");
        let value = squash(&value);
        let key: String = nfkc(&value)
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect();
        if value.is_empty() || key.is_empty() || !seen.insert(key) {
            continue;
        }
        out.push(value);
    }
    out
}

async fn create_listing_filter(mut options: Value) -> RowFilter {
    if !options.get("query").is_some_and(truthy) {
        return Arc::new(|_| async { true }.boxed());
    }
    if !options.get("exactPickMeta").is_some_and(truthy) {
        options["exactPickMeta"] = shared::call(
            "stack-filter.pickMetaFromSearch",
            json!([options.get("query"), options.get("category")]),
        )
        .await
        .unwrap_or(Value::Null);
    }
    let memo: Arc<Mutex<HashMap<String, bool>>> = Arc::default();
    let opts = Arc::new(options);
    Arc::new(move |row: Row| {
        let memo = memo.clone();
        let opts = opts.clone();
        async move {
            let raw = ["title", "name", "text"]
                .iter()
                .find_map(|k| row.get(*k).filter(|v| truthy(v)))
                .map(|v| js_string(Some(v)))
                .unwrap_or_default();
            let mut title = raw.trim().to_string();
            let kind = shared::call("resource-type.describe", json!([row]))
                .await
                .ok();
            if kind
                .as_ref()
                .and_then(|k| k.get("kind"))
                .and_then(Value::as_str)
                == Some("cloud")
            {
                title = shared::call("resource-type.matchingTitle", json!([title]))
                    .await
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or(title);
            }

            if title.is_empty() || title.ends_with('\u{2026}') || title.ends_with("...") {
                return true;
            }
            if let Some(hit) = memo.lock().get(&title) {
                return *hit;
            }
            match shared::call("stack-filter.listingCardBelongs", json!([title, *opts])).await {
                Ok(value) => {
                    let belongs = truthy(&value);
                    memo.lock().insert(title, belongs);
                    belongs
                }
                Err(_) => true,
            }
        }
        .boxed()
    })
}

fn merge_reasons(values: &[Option<&Value>]) -> String {
    let mut out: Vec<String> = Vec::new();
    for v in values.iter().flatten() {
        let s = js_string(Some(v));
        if truthy(v) && !out.contains(&s) {
            out.push(s);
        }
    }
    out.join("; ")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdditionalSource {
    WatchSoMuch,
    Torrentela,
}

impl AdditionalSource {
    pub const ALL: [Self; 2] = [Self::WatchSoMuch, Self::Torrentela];

    pub fn name(self) -> &'static str {
        match self {
            Self::WatchSoMuch => watchsomuch::SOURCE,
            Self::Torrentela => super::torrentela::SOURCE,
        }
    }

    pub fn is_progressive(name: &str) -> bool {
        Self::ALL.iter().any(|source| source.name() == name)
    }

    pub fn queries(self, keywords: &[String], listing: &Value) -> Vec<String> {
        let identity = listing.get("exactPickMeta").filter(|v| truthy(v));
        let mut queries = search_keywords(keywords, identity);
        if self == Self::WatchSoMuch {
            if let Some(imdb) = identity.and_then(|i| i.get("imdbId")).filter(|v| truthy(v)) {
                // The ID already selects the film. Only one catalogue query is needed.
                if queries.is_empty() {
                    queries.push(js_string(Some(imdb)));
                }
                queries.truncate(1);
            }
        }
        queries
    }
}

struct Coverage {
    queries: Mutex<IndexMap<String, Value>>,
    outer: ReportFn,
}

impl Coverage {
    fn new(outer: ReportFn) -> Arc<Coverage> {
        Arc::new(Coverage {
            queries: Mutex::default(),
            outer,
        })
    }

    fn report(&self, query: &str, info: Value) {
        let aggregate = {
            let mut c = self.queries.lock();
            let prior = c.get(query).cloned().unwrap_or(json!({}));
            let mut merged = prior.as_object().cloned().unwrap_or_default();
            for (k, v) in info.as_object().cloned().unwrap_or_default() {
                merged.insert(k, v);
            }
            let pages = number_or_zero(prior.get("pagesFetched"))
                .max(number_or_zero(info.get("pagesFetched")));
            merged.insert("pagesFetched".into(), json_num(pages));
            merged.insert(
                "partial".into(),
                json!(
                    prior.get("partial") == Some(&json!(true))
                        || info.get("partial") == Some(&json!(true))
                ),
            );
            merged.insert(
                "reason".into(),
                json!(merge_reasons(&[prior.get("reason"), info.get("reason")])),
            );
            c.insert(query.to_string(), Value::Object(merged));
            let values: Vec<&Value> = c.values().collect();
            let total: f64 = values
                .iter()
                .map(|v| number_or_zero(v.get("pagesFetched")))
                .sum();
            let reasons: Vec<Option<&Value>> = values.iter().map(|v| v.get("reason")).collect();
            json!({
                "pagesFetched": json_num(total),
                "failedRequests": values.iter().filter_map(|v| v["failedRequests"].as_u64()).sum::<u64>(),
                "partial": values.iter().any(|v| v.get("partial").is_some_and(truthy)),
                "reason": merge_reasons(&reasons),
                "skipped": !values.is_empty() && values.iter().all(|v| v.get("skipped").is_some_and(truthy)),
                "queries": values.len(),

                "listingLimit": values.iter().find_map(|v| v.get("listingLimit").filter(|s| truthy(s)).cloned()).unwrap_or(Value::Null),
            })
        };
        (self.outer)(aggregate);
    }

    fn for_query(self: &Arc<Self>, query: &str) -> ReportFn {
        let (coverage, query) = (self.clone(), query.to_string());
        Arc::new(move |info: Value| coverage.report(&query, info))
    }
}

struct AbortRelay(tokio::task::JoinHandle<()>);

impl Drop for AbortRelay {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn combined_signal(signal: Option<Signal>) -> (Option<Signal>, Option<AbortRelay>) {
    match (signal, current_signal()) {
        (Some(a), Some(b)) => {
            let child = b.child();
            let (watch, c) = (a, child.clone());
            let relay = AbortRelay(tokio::spawn(async move {
                tokio::select! {
                    _ = watch.cancelled() => c.abort(watch.reason()),
                    _ = c.cancelled() => {}
                }
            }));
            (Some(child), Some(relay))
        }
        (a, b) => (a.or(b), None),
    }
}

struct ResultSink {
    engine: Shared,
    media_type: String,
    signal: Option<Signal>,
    seen: Mutex<IndexMap<String, Row>>,
    committed: Mutex<HashSet<String>>,
    saved: AtomicUsize,
}

impl ResultSink {
    fn for_source(engine: &Shared, media_type: String, signal: Option<Signal>) -> ResultSink {
        ResultSink {
            engine: engine.clone(),
            media_type,
            signal,
            seen: Mutex::default(),
            committed: Mutex::default(),
            saved: AtomicUsize::new(0),
        }
    }

    fn on_rows(self: &Arc<Self>) -> OnRows {
        let sink = self.clone();
        Arc::new(move |rows: Vec<Row>| {
            let sink = sink.clone();
            async move { sink.deliver(rows).await }.boxed()
        })
    }

    async fn deliver(&self, rows: Vec<Row>) -> CrawlResult<()> {
        cancellation(self.signal.as_ref())?;
        let mut fresh = Vec::new();
        for item in rows {
            if item.get("category").and_then(Value::as_str) == Some("Other") {
                continue;
            }
            if let Some(row) = self.remember(item) {
                fresh.push(row);
            }
        }
        self.store(fresh).await
    }

    fn remember(&self, mut row: Row) -> Option<Row> {
        if !self.media_type.is_empty() {
            row.insert(
                "category".into(),
                json!(if self.media_type == "tv" {
                    "TV Shows"
                } else {
                    "Movies"
                }),
            );
        }
        let hash = js_string(row.get("info_hash"));
        let mut seen = self.seen.lock();
        if let Some(prior) = seen.get(&hash) {
            let n = |r: &Row, k: &str| number_or_zero(r.get(k));
            row.insert(
                "seeders".into(),
                json_num(n(prior, "seeders").max(n(&row, "seeders"))),
            );
            row.insert(
                "leechers".into(),
                json_num(n(prior, "leechers").max(n(&row, "leechers"))),
            );
            if prior.get("size_bytes").is_some_and(truthy) {
                row.insert("size_bytes".into(), prior["size_bytes"].clone());
                row.insert(
                    "size_text".into(),
                    prior.get("size_text").cloned().unwrap_or(Value::Null),
                );
            }
            if prior.get("published_date").is_some_and(truthy) {
                row.insert("published_date".into(), prior["published_date"].clone());
            }
            let same = |k: &str| row.get(k) == prior.get(k);
            if same("seeders") && same("leechers") && same("size_bytes") && same("published_date") {
                return None;
            }
        }
        seen.insert(hash, row.clone());
        Some(row)
    }

    async fn store(&self, rows: Vec<Row>) -> CrawlResult<()> {
        if rows.is_empty() {
            return Ok(());
        }
        struct UnsavedGuard<'a> {
            seen: &'a Mutex<IndexMap<String, Row>>,
            rows: Vec<Row>,
            armed: bool,
        }
        impl Drop for UnsavedGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    forget_unsaved(&mut self.seen.lock(), &self.rows);
                }
            }
        }
        let mut guard = UnsavedGuard {
            seen: &self.seen,
            rows: rows.clone(),
            armed: true,
        };
        match save_torrents(&self.engine, rows).await {
            Ok(saved) => {
                guard.armed = false;
                {
                    let mut committed = self.committed.lock();
                    for row in &guard.rows {
                        committed.insert(js_string(row.get("info_hash")));
                    }
                }
                self.saved.fetch_add(saved, Ordering::SeqCst);
                crate::engine::search::task::note_fetch_progress();
            }
            Err(message) => {
                drop(guard);
                return Err(CrawlError::new(message));
            }
        }
        cancellation(self.signal.as_ref())
    }

    fn found(&self) -> usize {
        self.committed.lock().len()
    }

    fn saved(&self) -> usize {
        self.saved.load(Ordering::SeqCst)
    }
}

pub async fn search_source(
    engine: &Shared,
    source: AdditionalSource,
    queries: &[String],
    log: &Log,
    listing: Value,
    signal: Option<Signal>,
    report: ReportFn,
) -> CrawlResult<usize> {
    let identity = listing.get("exactPickMeta").filter(|v| truthy(v)).cloned();
    let category = listing["category"].as_str().unwrap_or("All").to_owned();
    let media_type = match identity
        .as_ref()
        .and_then(|i| i.get("mediaType"))
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    {
        Some(m) => m.to_string(),
        None => shared::call("stack-filter.mediaTypeFromSuggestion", json!([category]))
            .await
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default(),
    };
    let requested_year = listing
        .get("query")
        .and_then(Value::as_str)
        .and_then(|q| crate::re!(r"\b(?:19|20)[0-9]{2}\b").find_iter(q).last())
        .map(|m| m.as_str().to_owned());
    let coverage = Coverage::new(report);
    let (signal, _relay) = combined_signal(signal);
    let filter = create_listing_filter(listing).await;
    let sink = Arc::new(ResultSink::for_source(engine, media_type, signal.clone()));
    let opts = AdapterOpts {
        requested_year,
        signal,
        filter: Some(filter),
        on_rows: Some(sink.on_rows()),
        identity,
        category,
        ..Default::default()
    };
    let saved = run_aliases(source, queries, &coverage, &sink, log, opts.clone()).await?;
    if source == AdditionalSource::Torrentela {
        let extra = capped_query(queries, &coverage.queries.lock(), opts.identity.as_ref());
        if let Some(query) = extra {
            // Reuse the same filter, request budget and deduplication sink.
            return run_aliases(source, &[query], &coverage, &sink, log, opts).await;
        }
    }
    Ok(saved)
}

// Only supplement successful, capped searches. Avoid repeating every alias or
// adding the premiere year to a series, which would exclude later seasons.
fn capped_query(
    queries: &[String],
    reports: &IndexMap<String, Value>,
    identity: Option<&Value>,
) -> Option<String> {
    if reports.values().any(|v| v["partial"] == true) {
        return None;
    }
    let title = queries.iter().find(|q| {
        reports.get(*q).and_then(|v| v.get("listingLimit")).is_some_and(truthy)
    })?;
    let mut variants = Vec::new();
    if let Some(movie) = identity.filter(|v| v["mediaType"] == "movie") {
        let year = js_string(movie.get("year"));
        if crate::re!(r"^(19|20)[0-9]{2}$").is_match(&year)
            && !title.split_whitespace().any(|word| word == year)
        {
            variants.push(format!("{title} {year}"));
        }
    }
    variants.push(squash(&title.replace('&', " and ").replace(['\'', '’'], "")));
    variants.push(crate::re!(r"(?i)\band\b").replace_all(title, "&").into_owned());
    variants.into_iter().find(|variant| {
        !variant.is_empty() && !queries.iter().any(|q| q.to_lowercase() == variant.to_lowercase())
    })
}

struct AliasAbort(Signal);

impl Drop for AliasAbort {
    fn drop(&mut self) {
        self.0
            .abort(CrawlError::new("Title queries ended").code("ABORT_ERR"));
    }
}

async fn run_aliases(
    source: AdditionalSource,
    queries: &[String],
    coverage: &Arc<Coverage>,
    sink: &ResultSink,
    log: &Log,
    opts: AdapterOpts,
) -> CrawlResult<usize> {
    let name = source.name();
    let signal = opts.signal.clone();

    let local = signal.as_ref().map(Signal::child).unwrap_or_default();
    let _abort = AliasAbort(local.clone());
    let mut failures: Vec<CrawlError> = Vec::new();
    let mut completed = 0;
    let concurrent = source == AdditionalSource::Torrentela;
    let concurrency = if concurrent { 2 } else { 1 };
    let pending: Vec<_> = queries
        .iter()
        .cloned()
        .map(|query| {
            let mut query_opts = AdapterOpts {
                signal: if concurrent {
                    Some(local.clone())
                } else {
                    signal.clone()
                },
                report: Some(coverage.for_query(&query)),
                ..opts.clone()
            };
            if let Some(on_rows) = query_opts.on_rows.take().filter(|_| concurrent) {
                let signal = local.clone();
                query_opts.on_rows = Some(Arc::new(move |rows| {
                    let (signal, on_rows) = (signal.clone(), on_rows.clone());
                    async move { signal.race(on_rows(rows)).await }.boxed()
                }));
            } else {
                query_opts.on_rows = opts.on_rows.clone();
            }
            let local = &local;
            let query_key = query.clone();
            async move {
                cancellation(Some(local))?;
                coverage.report(&query, json!({ "pagesFetched": 0 }));
                let rows = match source {
                    AdditionalSource::WatchSoMuch => {
                        watchsomuch::fetch_watchsomuch_rows(&sink.engine, &query, log, &query_opts)
                            .await
                    }
                    AdditionalSource::Torrentela => {
                        indexers::fetch_torrentela_rows(&sink.engine, &query, log, &query_opts)
                            .await
                    }
                }?;
                cancellation(Some(local))?;
                sink.deliver(rows).await
            }
            .map(move |result| (query_key, result))
        })
        .collect();
    let work = stream::iter(pending).buffer_unordered(concurrency);
    futures::pin_mut!(work);
    let mut settled = HashSet::new();
    while let Some((query, result)) = work.next().await {
        cancellation(signal.as_ref())?;
        settled.insert(query.clone());
        match result {
            Ok(()) => completed += 1,
            Err(err) => {
                cancellation(signal.as_ref())?;
                if err.code_is("TBOT_CANCELLED") {
                    return Err(err);
                }
                coverage.report(&query, json!({ "partial": true, "reason": err.message }));
                log(&format!("{name}: {}", err.message));
                let stop = stops_alias_loop(&err);
                failures.push(err);
                if stop {
                    local.abort(failures.last().unwrap().clone());
                    if concurrent {
                        for pending in queries.iter().filter(|q| !settled.contains(*q)) {
                            coverage.report(pending, json!({ "partial": true, "reason": format!("Skipped after another {name} title query failed.") }));
                        }
                    }
                    break;
                }
            }
        }
    }
    if let Some(error) = failures.iter().find(|e| {
        crate::engine::search::scheduler::is_rate_limit_error(e)
            || matches!(e.status, Some(401 | 403))
    }) {
        return Err(error.clone());
    }
    if completed == 0 && !failures.is_empty() && sink.found() == 0 {
        return Err(failures.remove(0));
    }
    let found = sink.found();
    log(&format!(
        "{name}: Found {found} relevant releases across {completed} title queries."
    ));
    Ok(sink.saved())
}

pub(super) fn stops_alias_loop(err: &CrawlError) -> bool {
    crate::engine::search::scheduler::is_rate_limit_error(err) || err.code_is("TBOT_REQUEST_LIMIT") || err.code_is("TBOT_SOURCE_BLOCKED") ||
    [401, 403, 429].contains(&err.status.unwrap_or(0)) || crate::re!(r"(?i)unavailable|unreachable|could not be reached|all endpoints|challenge|captcha|timed? ?out|ECONN|ENOTFOUND|TLS").is_match(&err.message)
}

fn forget_unsaved(seen: &mut IndexMap<String, Row>, rows: &[Row]) {
    for row in rows {
        let hash = js_string(row.get("info_hash"));
        if seen.get(&hash).is_some_and(|r| r == row) {
            seen.shift_remove(&hash);
        }
    }
}

#[cfg(test)]
mod planning_tests {
    use super::*;

    #[test]
    fn supplement_only_capped_successful_searches() {
        let title = "Example".to_owned();
        let terms = vec![title.clone()];
        let movie = json!({"mediaType":"movie","year":2020});
        let mut reports = IndexMap::new();
        reports.insert(title.clone(), json!({"pagesFetched":1}));
        assert_eq!(capped_query(&terms, &reports, Some(&movie)), None);
        reports.insert(title.clone(), json!({"listingLimit":"50"}));
        assert_eq!(capped_query(&terms, &reports, Some(&movie)).as_deref(), Some("Example 2020"));
        assert_eq!(capped_query(&terms, &reports, Some(&json!({"mediaType":"tv","year":2020}))), None);
        assert_eq!(capped_query(&[title.clone(), "Example 2020".into()], &reports, Some(&movie)), None);
        reports.insert("Other".into(), json!({"partial":true}));
        assert_eq!(capped_query(&terms, &reports, Some(&movie)), None);
    }

    #[test]
    fn progressive_sources_keep_alias_order_and_imdb_fallback() {
        use AdditionalSource::*;
        let listing = json!({"exactPickMeta":{"imdbId":"tt1234567","searchAliases":["Other", "EXAMPLE", "Other (2020)"]}});
        let terms = vec!["Example (2020)".to_owned()];
        assert_eq!(WatchSoMuch.queries(&terms, &listing), ["Example"]);
        assert_eq!(Torrentela.queries(&terms, &listing), ["Example", "Other"]);
        let id_only = json!({"exactPickMeta":{"imdbId":"tt1234567"}});
        assert_eq!(WatchSoMuch.queries(&[], &id_only), ["tt1234567"]);
        assert!(Torrentela.queries(&[], &id_only).is_empty());
        let live = crate::engine::native_shared::catalogue::LIVE;
        assert_eq!(
            live.iter()
                .copied()
                .filter(|s| AdditionalSource::is_progressive(s))
                .collect::<Vec<_>>(),
            AdditionalSource::ALL.map(|s| s.name())
        );
    }
}
