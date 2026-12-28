use super::runtime::{cancellation, normalize_row, AdapterOpts, OnRows, RowFilter};
use super::{filmparser, torrentela, watchsomuch};
use crate::engine::credentials::FILMPARSER_SOURCE;
use crate::engine::search::library::write::save_torrents;
use crate::engine::search::task::{current_signal, CrawlError, CrawlResult, Signal};
use crate::engine::search::util::{js_string, json_num, nfkc, number_or_zero, squash, truthy, Row};
use crate::engine::search::{Log, ReportFn};
use crate::engine::shared;
use crate::engine::Shared;
use futures::future::BoxFuture;
use futures::FutureExt;
use futures::{stream, StreamExt};
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

pub const ADDITIONAL_SOURCES: [&str; 3] = ["WatchSoMuch", "Torrentela", FILMPARSER_SOURCE];

pub struct SearchOptions {
    pub listing_filter: Option<Value>,
    pub category: String,
    pub defer_details: bool,
    pub signal: Option<Signal>,
    pub report: Option<ReportFn>,
}

pub fn search_keywords(keywords: &[String], identity: Option<&Value>) -> Vec<String> {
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
        if value.is_empty()
            || crate::engine::search::util::has_cjk(&value)
            || key.is_empty()
            || !seen.insert(key)
        {
            continue;
        }
        out.push(value);
    }
    out
}

pub async fn create_listing_filter(options: Value) -> RowFilter {
    if !options.get("query").is_some_and(truthy) {
        return Arc::new(|_| async { true }.boxed());
    }
    let mut opts = options.clone();
    if !options.get("exactPickMeta").is_some_and(truthy) {
        opts["exactPickMeta"] = shared::call(
            "stack-filter.pickMetaFromSearch",
            json!([options.get("query"), options.get("category")]),
        )
        .await
        .unwrap_or(Value::Null);
    }
    let memo: Arc<Mutex<HashMap<String, bool>>> = Arc::default();
    let opts = Arc::new(opts);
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

                Err(error) => {
                    crate::log::log(format!(
                        "[Search] Listing relevance check failed; keeping \"{title}\": {error}"
                    ));
                    true
                }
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
enum AdditionalSource {
    WatchSoMuch,
    Torrentela,
    Filmparser,
}

impl AdditionalSource {
    const ALL: [AdditionalSource; 3] = [
        AdditionalSource::WatchSoMuch,
        AdditionalSource::Torrentela,
        AdditionalSource::Filmparser,
    ];

    fn parse(name: &str) -> Option<AdditionalSource> {
        AdditionalSource::ALL
            .into_iter()
            .find(|source| source.name() == name)
    }

    fn name(self) -> &'static str {
        match self {
            AdditionalSource::WatchSoMuch => "WatchSoMuch",
            AdditionalSource::Torrentela => "Torrentela",
            AdditionalSource::Filmparser => FILMPARSER_SOURCE,
        }
    }

    fn streams_prepared_rows(self) -> bool {
        match self {
            AdditionalSource::WatchSoMuch | AdditionalSource::Torrentela => true,
            AdditionalSource::Filmparser => false,
        }
    }

    fn overlaps_title_queries(self) -> bool {
        match self {
            AdditionalSource::Filmparser | AdditionalSource::Torrentela => true,
            AdditionalSource::WatchSoMuch => false,
        }
    }

    fn can_defer_details(self) -> bool {
        match self {
            AdditionalSource::WatchSoMuch | AdditionalSource::Torrentela => true,
            AdditionalSource::Filmparser => false,
        }
    }
}

struct QueryPlan {
    identity: Option<Value>,
    category: String,
    media_type: String,
    queries: Vec<String>,
}

async fn plan_queries(
    source: AdditionalSource,
    keywords: &[String],
    options: &SearchOptions,
) -> CrawlResult<QueryPlan> {
    let identity = options
        .listing_filter
        .as_ref()
        .and_then(|f| f.get("exactPickMeta"))
        .filter(|v| truthy(v))
        .cloned();
    let category = if !options.category.is_empty() {
        options.category.clone()
    } else {
        options
            .listing_filter
            .as_ref()
            .and_then(|f| f.get("category"))
            .and_then(Value::as_str)
            .unwrap_or("All")
            .to_string()
    };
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
    let mut queries = match source {
        AdditionalSource::Filmparser => {
            let chinese = options
                .listing_filter
                .as_ref()
                .and_then(|f| f.get("chineseQuery"))
                .and_then(Value::as_str)
                .map(str::to_string);
            filmparser::bilingual_keywords(keywords, identity.as_ref(), chinese.as_deref())
        }
        AdditionalSource::WatchSoMuch | AdditionalSource::Torrentela => {
            search_keywords(keywords, identity.as_ref())
        }
    };
    let imdb = identity
        .as_ref()
        .and_then(|i| i.get("imdbId"))
        .filter(|v| truthy(v))
        .map(|v| js_string(Some(v)));
    if queries.is_empty() && source == AdditionalSource::WatchSoMuch {
        if let Some(imdb) = &imdb {
            queries = vec![imdb.clone()];
        }
    }
    if queries.is_empty() {
        return Err(CrawlError::new(format!(
            "{}: no usable title translation is available",
            source.name()
        )));
    }

    if imdb.is_some() && source == AdditionalSource::WatchSoMuch {
        queries.truncate(1);
    }
    Ok(QueryPlan {
        identity,
        category,
        media_type,
        queries,
    })
}

impl QueryPlan {
    fn listing(&self, options: &SearchOptions) -> Value {
        options.listing_filter.clone().unwrap_or_else(|| {
            let query = self
                .identity
                .as_ref()
                .and_then(|i| i.get("title"))
                .filter(|v| truthy(v))
                .cloned()
                .unwrap_or_else(|| json!(self.queries[0]));
            json!({ "query": query, "category": self.category, "exactPickMeta": self.identity })
        })
    }
}

struct Coverage {
    queries: Mutex<IndexMap<String, Value>>,
    outer: Option<ReportFn>,
}

impl Coverage {
    fn new(outer: Option<ReportFn>) -> Arc<Coverage> {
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
                "partial": values.iter().any(|v| v.get("partial").is_some_and(truthy)),
                "reason": merge_reasons(&reasons),
                "skipped": !values.is_empty() && values.iter().all(|v| v.get("skipped").is_some_and(truthy)),
                "queries": values.len(),

                "listingLimit": values.iter().find_map(|v| v.get("listingLimit").filter(|s| truthy(s)).cloned()).unwrap_or(Value::Null),
            })
        };
        if let Some(report) = &self.outer {
            report(aggregate);
        }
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

type Normalize = Arc<dyn Fn(Row) -> BoxFuture<'static, Option<Row>> + Send + Sync>;
type Save = Arc<dyn Fn(Vec<Row>) -> BoxFuture<'static, Result<usize, String>> + Send + Sync>;

struct ResultSink {
    prepared: bool,
    normalize: Normalize,
    filter: RowFilter,
    save: Save,
    media_type: String,
    signal: Option<Signal>,
    seen: Mutex<IndexMap<String, Row>>,
    committed: Mutex<HashSet<String>>,
    saved: AtomicUsize,
}

impl ResultSink {
    fn new(
        prepared: bool,
        normalize: Normalize,
        filter: RowFilter,
        save: Save,
        media_type: String,
        signal: Option<Signal>,
    ) -> ResultSink {
        ResultSink {
            prepared,
            normalize,
            filter,
            save,
            media_type,
            signal,
            seen: Mutex::default(),
            committed: Mutex::default(),
            saved: AtomicUsize::new(0),
        }
    }

    fn for_source(
        engine: &Shared,
        source: AdditionalSource,
        filter: RowFilter,
        media_type: String,
        signal: Option<Signal>,
    ) -> ResultSink {
        let name = source.name();
        let normalize: Normalize =
            Arc::new(move |row: Row| async move { normalize_row(&row, Some(name)).await }.boxed());
        let engine = engine.clone();
        let save: Save = Arc::new(move |rows: Vec<Row>| {
            let engine = engine.clone();
            async move { save_torrents(&engine, rows).await }.boxed()
        });
        ResultSink::new(
            source.streams_prepared_rows(),
            normalize,
            filter,
            save,
            media_type,
            signal,
        )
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
            let row = if self.prepared {
                item
            } else {
                let Some(row) = (self.normalize)(item).await else {
                    continue;
                };
                if !(self.filter)(row.clone()).await {
                    continue;
                }
                row
            };
            if let Some(row) = self.remember(row) {
                fresh.push(row);
            }
        }
        self.store(fresh).await
    }

    async fn finish(&self, rows: Vec<Row>) -> CrawlResult<()> {
        if self.prepared {
            return self.deliver(rows).await;
        }

        cancellation(self.signal.as_ref())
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
        match (self.save)(rows).await {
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
    name: &str,
    keywords: &[String],
    log: &Log,
    options: SearchOptions,
) -> CrawlResult<usize> {
    let Some(source) = AdditionalSource::parse(name) else {
        return Err(CrawlError::new(format!("Unknown source: {name}")));
    };
    let plan = plan_queries(source, keywords, &options).await?;
    let coverage = Coverage::new(options.report.clone());
    let (signal, _relay) = combined_signal(options.signal.clone());
    let listing_options = plan.listing(&options);
    let filter = create_listing_filter(listing_options).await;
    let sink = Arc::new(ResultSink::for_source(
        engine,
        source,
        filter.clone(),
        plan.media_type.clone(),
        signal.clone(),
    ));
    let opts = AdapterOpts {
        signal,
        filter: Some(filter),
        on_rows: Some(sink.on_rows()),
        defer_details: source.can_defer_details() && options.defer_details,
        identity: plan.identity.clone(),
        category: plan.category.clone(),
        ..Default::default()
    };
    let fp_state = match source {
        AdditionalSource::Filmparser => Some(filmparser::AdapterState {
            client: filmparser::default_client(engine),
            seen: Mutex::new(HashSet::new()),
            claims: Mutex::default(),
        }),
        AdditionalSource::WatchSoMuch | AdditionalSource::Torrentela => None,
    };
    let fp_state = fp_state.as_ref();
    if let Some(state) = fp_state {
        let shortcut_opts = AdapterOpts {
            report: options.report.clone(),
            ..opts.clone()
        };
        if filmparser::try_douban_rows(state, &plan.queries, log, &shortcut_opts)
            .await?
            .is_some()
        {
            return Ok(sink.saved());
        }
    }
    let fetch = move |query: String, opts: AdapterOpts| async move {
        match source {
            AdditionalSource::WatchSoMuch => {
                watchsomuch::fetch_watchsomuch_rows(engine, &query, log, &opts).await
            }
            AdditionalSource::Torrentela => {
                torrentela::fetch_torrentela_rows(engine, &query, log, &opts).await
            }
            AdditionalSource::Filmparser => match fp_state {
                Some(state) => filmparser::fetch_filmparser_rows(state, &query, log, &opts).await,
                None => Err(CrawlError::new("Filmparser client unavailable")),
            },
        }
    };
    run_aliases(source, &plan.queries, &coverage, &sink, log, opts, fetch).await
}

struct AliasAbort(Signal);

impl Drop for AliasAbort {
    fn drop(&mut self) {
        self.0
            .abort(CrawlError::new("Title queries ended").code("ABORT_ERR"));
    }
}

async fn run_aliases<F, Fut>(
    source: AdditionalSource,
    queries: &[String],
    coverage: &Arc<Coverage>,
    sink: &ResultSink,
    log: &Log,
    opts: AdapterOpts,
    fetch: F,
) -> CrawlResult<usize>
where
    F: Fn(String, AdapterOpts) -> Fut,
    Fut: Future<Output = CrawlResult<Vec<Row>>>,
{
    let name = source.name();
    let signal = opts.signal.clone();

    let local = signal.as_ref().map(Signal::child).unwrap_or_default();
    let _abort = AliasAbort(local.clone());
    let mut failures: Vec<CrawlError> = Vec::new();
    let mut completed = 0;
    let concurrent = source.overlaps_title_queries();
    let concurrency = if concurrent { queries.len().max(1) } else { 1 };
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
            let fetch = &fetch;
            let local = &local;
            let query_key = query.clone();
            async move {
                cancellation(Some(local))?;
                coverage.report(&query, json!({ "pagesFetched": 0 }));
                let rows = fetch(query.clone(), query_opts).await?;
                cancellation(Some(local))?;
                sink.finish(rows).await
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
                coverage.report(&query, json!({ "partial": true, "reason": err.message }));
                log(&format!("{name}: {}", err.message));
                let stop = stops_alias_loop(&err);
                failures.push(err);
                if stop {
                    local.abort(failures.last().unwrap().clone());
                    if concurrent {
                        let label = if source == AdditionalSource::Filmparser {
                            "Filmparser"
                        } else {
                            name
                        };
                        for pending in queries.iter().filter(|q| !settled.contains(*q)) {
                            coverage.report(pending, json!({ "partial": true, "reason": format!("Skipped after another {label} title query failed.") }));
                        }
                    }
                    break;
                }
            }
        }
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

fn stops_alias_loop(err: &CrawlError) -> bool {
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
