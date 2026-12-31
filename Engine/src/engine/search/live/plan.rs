use super::run::PlannedTask;
use super::SearchObj;
use crate::engine::search::library::{search::source_key, translate};
use crate::engine::search::sources;
use crate::engine::search::task::{CrawlError, CrawlResult};
use crate::engine::search::util::{has_cjk, squash, truthy};
use crate::engine::search::{Log, ReportFn};
use crate::engine::Shared;
use futures::FutureExt;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;

pub(super) fn is_cjk_query(query: &str) -> bool {
    crate::re!(r"[\u{4e00}-\u{9fff}\u{3040}-\u{30ff}\u{ac00}-\u{d7af}]").is_match(query)
}

pub(super) fn translation_input(query: &str) -> String {
    let a = crate::re!(r"[\s]*[(\[\u{3010}\u{ff08}]\s*(?:19|20)[0-9]{2}\s*[)\]\u{3011}\u{ff09}]")
        .replace_all(query, "");
    let b =
        crate::re!(r"[\s]*[(\[\u{3010}\u{ff08}][^)\u{ff09}\]\u{3011}]{0,30}[)\]\u{3011}\u{ff09}]")
            .replace_all(&a, "");
    let trimmed = b.trim();
    strip_source_search_year(if trimmed.is_empty() { query } else { trimmed })
}

pub(super) fn strip_source_search_year(value: &str) -> String {
    squash(&crate::re!(r"\s*\((?:19|20)[0-9]{2}\)\s*$").replace(value, ""))
}

fn strip_ascii_colons(value: &str) -> String {
    squash(&value.replace(':', " "))
}

#[derive(Debug, PartialEq)]
pub(super) struct Keywords {
    pub(super) english_query: String,
    pub(super) chinese_query: String,
    pub(super) english_source_query: String,
    pub(super) chinese_source_query: String,
    pub(super) fetch: Vec<String>,
    pub(super) english: Vec<String>,
    pub(super) chinese: Vec<String>,
    pub(super) original_query: Option<String>,
}

impl Keywords {
    pub(super) fn new(
        query: &str,
        for_translation: &str,
        cjk_input: bool,
        translation: Option<&str>,
        selected: bool,
    ) -> Self {
        let untranslated = if for_translation.is_empty() {
            query.trim()
        } else {
            for_translation
        }
        .to_string();
        let translated = translation.map_or_else(|| untranslated.clone(), str::to_string);
        let (english_query, chinese_query) = if cjk_input {
            (translated, untranslated)
        } else {
            (untranslated, translated)
        };
        let english_source_query = strip_ascii_colons(&strip_source_search_year(&english_query));
        let chinese_source_query = strip_ascii_colons(&strip_source_search_year(&chinese_query));
        let mut fetch: Vec<String> = Vec::new();
        let minimum = if selected { 1 } else { 2 };
        for keyword in [&english_source_query, &chinese_source_query] {
            let cleaned = squash(keyword);
            if cleaned.chars().count() >= minimum
                && !fetch
                    .iter()
                    .any(|k| k.to_lowercase() == cleaned.to_lowercase())
            {
                fetch.push(cleaned);
            }
        }
        let long_enough = |s: &str| s.trim().chars().count() >= minimum;
        let english = if has_cjk(&english_source_query) || !long_enough(&english_source_query) {
            vec![]
        } else {
            vec![english_source_query.clone()]
        };
        let chinese = if has_cjk(&chinese_source_query) && long_enough(&chinese_source_query) {
            vec![chinese_source_query.clone()]
        } else {
            vec![]
        };
        let original_query = match translation {
            Some(english) if cjk_input && english != chinese_query => {
                Some(for_translation.to_string())
            }
            Some(chinese) if !cjk_input && chinese != english_query => Some(english_query.clone()),
            _ => None,
        };
        Keywords {
            english_query,
            chinese_query,
            english_source_query,
            chinese_source_query,
            fetch,
            english,
            chinese,
            original_query,
        }
    }
}

pub(super) fn requested_release_year(
    query: &str,
    for_translation: &str,
    cjk_input: bool,
    translated: bool,
) -> Option<Value> {
    crate::re!(r"(?-u:\b)(19[0-9]{2}|20[0-9]{2})(?-u:\b)")
        .captures(query)
        .and_then(|c| c[1].parse::<i64>().ok())
        .or_else(|| {
            if !cjk_input && translated {
                translate::translation_year(for_translation)
            } else {
                None
            }
        })
        .map(|year| json!(year))
}

const EARLY_SOURCES: [&str; 4] = [
    "Knaben",
    "BitSearch API",
    "LimeTorrents",
    "Torrent Claw (VIP)",
];

pub(super) struct SourceFilter {
    pub(super) names: Vec<&'static str>,
}

impl SourceFilter {
    pub(super) fn restricted_param(enabled: &str, operator: Option<&str>) -> String {
        let Some(operator) = operator else {
            return enabled.to_string();
        };
        Self::new(enabled)
            .names
            .into_iter()
            .find(|name| source_key(name).eq_ignore_ascii_case(source_key(operator)))
            .unwrap_or("")
            .to_string()
    }

    pub(super) fn new(sources: &str) -> Self {
        use crate::engine::native_shared::catalogue::LIVE;
        if sources == "All" {
            return Self {
                names: LIVE.to_vec(),
            };
        }
        // Keep the user's order, using the same canonical names for progress and tasks.
        let mut selected = Vec::new();
        for key in sources.split(',').map(source_key) {
            if let Some(&name) = LIVE
                .iter()
                .find(|name| source_key(name).eq_ignore_ascii_case(key))
            {
                if !selected.contains(&name) {
                    selected.push(name);
                }
            }
        }
        Self { names: selected }
    }

    pub(super) fn split_for_search(self, cjk: bool) -> (Self, Self) {
        let (early, later) = self
            .names
            .into_iter()
            .partition(|name| !cjk && EARLY_SOURCES.contains(name));
        (Self { names: early }, Self { names: later })
    }

    fn includes(&self, name: &str) -> bool {
        self.names.contains(&name)
    }
}

fn task<I, F, Fut>(name: &str, engine: &Shared, input: I, search: F) -> PlannedTask
where
    I: Clone + Send + Sync + 'static,
    F: Fn(Shared, I, Log) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = CrawlResult<usize>> + Send + 'static,
{
    let engine = engine.clone();
    PlannedTask {
        name: name.to_string(),
        run: Arc::new(move |log| search(engine.clone(), input.clone(), log).boxed()),
    }
}

pub(super) fn plan_tasks(
    engine: &Shared,
    obj: &Option<Arc<SearchObj>>,
    keywords: &Keywords,
    filter: &SourceFilter,
    listing_filter: &Value,
) -> Vec<PlannedTask> {
    let mut tasks: Vec<PlannedTask> = Vec::new();
    if filter.includes("AList") {
        for keyword in &keywords.fetch {
            tasks.push(task(
                "AList",
                engine,
                keyword.clone(),
                |e, kw, log| async move { sources::alist::search(&e, &kw, &log).await },
            ));
        }
    }
    if filter.includes("Knaben") {
        for keyword in &keywords.english {
            tasks.push(task(
                "Knaben",
                engine,
                (keyword.clone(), obj.clone()),
                |e, (kw, obj), log| async move {
                    sources::knaben::search_with_report(
                        &e,
                        &kw,
                        &log,
                        Some(merge_coverage(obj, "Knaben", &kw)),
                    )
                    .await
                },
            ));
        }
    }
    if filter.includes("Mini4k") {
        let both = vec![
            keywords.chinese_source_query.clone(),
            keywords.english_source_query.clone(),
        ];
        let imdb = listing_filter
            .pointer("/exactPickMeta/imdbId")
            .and_then(Value::as_str)
            .map(str::to_string);
        tasks.push(task(
            "Mini4k",
            engine,
            (both, imdb, obj.clone()),
            |e, (kws, imdb, obj), log| async move {
                let found = sources::mini4k::search(&e, &kws, imdb.as_deref(), &log).await;

                if let Some(obj) = obj.filter(|_| sources::mini4k::login_running(&e)) {
                    note_mini4k_sign_in(&obj);
                }
                found
            },
        ));
    }
    if filter.includes("BitSearch API") {
        if sources::bitsearch::is_quota_blocked(engine) {
            let until = sources::bitsearch::quota_reset_at(engine).unwrap_or_default();
            tasks.push(task("BitSearch API", engine, until, |_, until, log| async move {
                log(&format!("BitSearch API: skipped because the daily quota is exhausted until {until}."));
                Err(CrawlError::new(format!("BitSearch API free tier limit; retry after {until}")).rate_limited().code(sources::bitsearch::ACCOUNT_QUOTA_CODE))
            }));
        } else if !keywords.english.is_empty() {
            tasks.push(task(
                "BitSearch API",
                engine,
                (keywords.english.clone(), obj.clone()),
                |e, (kws, obj), log| async move {
                    let mut total = 0;
                    for kw in &kws {
                        total += sources::bitsearch::search_with_report(
                            &e,
                            kw,
                            &log,
                            Some(merge_coverage(obj.clone(), "BitSearch API", kw)),
                        )
                        .await?;
                    }
                    Ok(total)
                },
            ));
        }
    }
    if filter.includes("BT4G") && !keywords.english.is_empty() {
        let input = (
            keywords.english[0].clone(),
            listing_filter.clone(),
            obj.clone(),
        );
        tasks.push(task(
            "BT4G",
            engine,
            input,
            |e, (title, listing, obj), log| async move {
                sources::bt4g::search(
                    &e,
                    &title,
                    listing["category"].as_str().unwrap_or("All"),
                    &listing,
                    &log,
                    Some(merge_coverage(obj, "BT4G", &title)),
                )
                .await
            },
        ));
    }
    if filter.includes("LimeTorrents") {
        for keyword in &keywords.english {
            tasks.push(task(
                "LimeTorrents",
                engine,
                (keyword.clone(), obj.clone()),
                |e, (kw, obj), log| async move {
                    sources::limetorrents::search(
                        &e,
                        &kw,
                        &log,
                        Some(merge_coverage(obj, "LimeTorrents", &kw)),
                    )
                    .await
                },
            ));
        }
    }
    use sources::additional::AdditionalSource;
    for source in AdditionalSource::ALL {
        let name = source.name();
        if !filter.includes(name) {
            continue;
        }
        let terms = if source == AdditionalSource::WatchSoMuch && keywords.english.is_empty() {
            &keywords.chinese
        } else {
            &keywords.english
        };
        let queries = source.queries(terms, listing_filter);
        if queries.is_empty() {
            continue;
        }
        let input = (queries, listing_filter.clone(), obj.clone());
        tasks.push(task(
            name,
            engine,
            input,
            move |e, (queries, listing, obj), log| async move {
                let signal = obj.as_ref().map(|o| o.abort.clone());
                let report = merge_coverage(obj, name, "all");
                sources::additional::search_source(
                    &e, source, &queries, &log, listing, signal, report,
                )
                .await
            },
        ));
    }
    if filter.includes("SeedHub") {
        let shared_seen: Arc<Mutex<HashSet<String>>> = Arc::default();
        for keyword in if keywords.chinese.is_empty() {
            &keywords.english
        } else {
            &keywords.chinese
        } {
            let input = (
                keyword.clone(),
                shared_seen.clone(),
                listing_filter.clone(),
                obj.clone(),
            );
            tasks.push(task(
                "SeedHub",
                engine,
                input,
                |e, (kw, seen, listing, obj), log| async move {
                    sources::seedhub::search(
                        &e,
                        &kw,
                        &log,
                        seen,
                        Some(listing),
                        Some(merge_coverage(obj, "SeedHub", &kw)),
                    )
                    .await
                },
            ));
        }
    }
    if filter.includes("Torrent Claw (VIP)") {
        for keyword in &keywords.english {
            tasks.push(task(
                "Torrent Claw (VIP)",
                engine,
                (keyword.clone(), obj.clone()),
                |e, (kw, obj), log| async move {
                    sources::torrentclaw::search(
                        &e,
                        &kw,
                        &log,
                        Some(merge_coverage(obj, "Torrent Claw (VIP)", &kw)),
                    )
                    .await
                },
            ));
        }
    }
    tasks
}

pub(super) fn note_mini4k_sign_in(obj: &SearchObj) {
    if let Some(src) = obj.state.lock().sources.get_mut("Mini4k") {
        src.insert("signingIn".into(), json!(true));
    }
}

// Each adapter reports cumulative progress for one keyword. Replace that
// keyword's latest snapshot, then add across keywords once, including retries.
fn merge_coverage(obj: Option<Arc<SearchObj>>, source: &'static str, query: &str) -> ReportFn {
    let key = query.to_lowercase();
    Arc::new(move |coverage| {
        let Some(obj) = &obj else { return };
        let mut state = obj.state.lock();
        if state.is_finished || state.is_cancelled {
            return;
        }
        if let Some(src) = state.sources.get_mut(source) {
            record_coverage(src, &key, coverage);
        }
    })
}

fn record_coverage(src: &mut serde_json::Map<String, Value>, key: &str, coverage: Value) {
    let mut reports = src
        .remove("coverage")
        .and_then(|mut c| c.get_mut("queries").map(Value::take))
        .and_then(|v| match v {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default();
    let mut merged = coverage.as_object().cloned().unwrap_or_default();
    reports.insert(key.to_string(), coverage);
    for field in [
        "pagesFetched",
        "pagesRequested",
        "pagesFailed",
        "detailsFetched",
        "detailsRequested",
        "results",
        "rows",
    ] {
        let mut counts = reports
            .values()
            .filter_map(|r| r.get(field)?.as_u64())
            .peekable();
        if counts.peek().is_some() {
            merged.insert(field.into(), json!(counts.fold(0u64, u64::saturating_add)));
        }
    }
    let partial = reports
        .values()
        .any(|v| v.get("partial").is_some_and(truthy));
    let mut reasons = Vec::new();
    for reason in reports
        .values()
        .filter_map(|v| v.get("reason")?.as_str())
        .filter(|s| !s.is_empty())
    {
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }
    merged.insert("reason".into(), json!(reasons.join("; ")));
    merged.insert("partial".into(), json!(partial));
    merged.insert("queries".into(), Value::Object(reports));
    src.insert("partial".into(), json!(partial));
    src.insert("coverage".into(), Value::Object(merged));
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    #[test]
    fn source_selection_matches_the_phone_and_preserves_order() {
        let all = SourceFilter::new("All");
        assert_eq!(all.names, crate::engine::native_shared::catalogue::LIVE);
        assert_eq!(all.names.len(), 10);
        let (early, later) = SourceFilter::new("All").split_for_search(false);
        assert_eq!(early.names, EARLY_SOURCES);
        assert_eq!(later.names.len(), 6);
        assert!(later.names.iter().all(|s| !early.includes(s)));
        let (early, later) = SourceFilter::new("All").split_for_search(true);
        assert!(early.names.is_empty());
        assert_eq!(later.names, all.names);
        let subset = SourceFilter::new(" bitsearch,Unknown,SeedHub,BitSearch API,torrentclaw ");
        assert_eq!(
            subset.names,
            ["BitSearch API", "SeedHub", "Torrent Claw (VIP)"]
        );
        assert_eq!(SourceFilter::restricted_param("SeedHub", Some("AList")), "");
        assert_eq!(
            SourceFilter::restricted_param("All", Some("bitsearch")),
            "BitSearch API"
        );
    }

    #[test]
    fn retries_replace_only_their_own_query() {
        let mut src = serde_json::Map::new();
        for (q, n) in [("one", 1), ("two", 2), ("two", 3)] {
            record_coverage(
                &mut src,
                q,
                json!({"pagesRequested":3,"pagesFetched":n,"partial":n<3}),
            );
        }
        assert_eq!(src["coverage"]["pagesRequested"], 6);
        assert_eq!(src["coverage"]["pagesFetched"], 4);
        assert_eq!(src["partial"], true);
    }
}
