use super::translate;
use crate::engine::search::util::{squash, strip_accents, Row};
use crate::engine::Shared;
use crate::log::log;
use crate::re;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedQuery {
    pub title_with_year: String,
    pub clean_query: String,
    pub requested_release_year: Option<i64>,
    pub extracted_qualities: Vec<String>,
    pub extracted_source: Option<String>,
}

pub(crate) fn source_key(raw: &str) -> &str {
    let name = raw.trim();
    if name.eq_ignore_ascii_case("115API") || name.eq_ignore_ascii_case("115Sheet") {
        "115"
    } else if name.eq_ignore_ascii_case("BitSearch API") {
        "bitsearch"
    } else if name.eq_ignore_ascii_case("torrentclaw") {
        "Torrent Claw (VIP)"
    } else {
        name
    }
}

impl ParsedQuery {
    pub(crate) fn sources<'a>(&'a self, explicit: &'a str) -> Vec<&'a str> {
        let raw = if explicit.is_empty() || explicit == "All" {
            self.extracted_source.as_deref().unwrap_or("")
        } else {
            explicit
        };
        raw.split(',')
            .map(source_key)
            .filter(|s| !s.is_empty())
            .collect()
    }

    pub(crate) fn matches_row(&self, title: &str, source: &str, allowed: &[&str]) -> bool {
        if !allowed.is_empty()
            && !source.split(',').any(|token| {
                let key = source_key(token);
                allowed.iter().any(|name| key.eq_ignore_ascii_case(name))
            })
        {
            return false;
        }
        if self.extracted_qualities.is_empty() {
            return true;
        }
        let lower = title.to_ascii_lowercase();
        self.extracted_qualities.iter().all(|quality| match quality.as_str() {

            "4k" | "2160p" => {
                re!(r"(?:^|[^0-9])(?:2160p|(?:3840|4096)\s*[x×]\s*2160(?:[^0-9]|$))").is_match(&lower)
                    || (re!(r"(?:^|[^a-z0-9])(?:uhd)?4k(?:$|[^a-z0-9]|uhd|hdr|dv|hevc|[xh]26[45]|web|blu)").is_match(&lower)
                        && !re!(r"(?:^|[^0-9])(?:(?:360|480|540|576|720|900|1080|1440)[pi]|(?:1920|1280)\s*[x×]\s*(?:1080|720))").is_match(&lower))
            }
            "1080p" => re!(r"(?:^|[^0-9])1080p").is_match(&lower),
            "720p" => re!(r"(?:^|[^0-9])720p").is_match(&lower),
            other => quality_spellings(other).iter().any(|s| lower.contains(s)),
        })
    }
}

pub(crate) fn quality_spellings(quality: &str) -> Vec<&str> {
    match quality {
        "4k" | "2160p" => vec!["4k", "2160"],
        "bluray" | "blu-ray" => vec!["bluray", "blu-ray", "blu ray"],
        "webdl" | "web-dl" => vec!["web-dl", "webdl", "web dl"],
        other => vec![other],
    }
}

pub(crate) fn parse_query_operators(raw_query: &str, explicit_source: &str) -> ParsedQuery {
    let mut working = raw_query.trim().to_string();
    let mut extracted_qualities: Vec<String> = Vec::new();
    let mut extracted_source = None;
    let mut requested_release_year = None;

    if !working.is_empty() {
        requested_release_year = re!(r"\((19[0-9]{2}|20[0-9]{2})\)\s*$")
            .captures(&working)
            .and_then(|c| c[1].parse().ok());
        let quality_re = re!(r"(?i)(?-u:\b)(4k|1080p|720p|2160p|remux|blu-?ray|web-?dl)(?-u:\b)");
        for m in quality_re.find_iter(&working) {
            let found = m.as_str().to_lowercase();
            if !extracted_qualities.contains(&found) {
                extracted_qualities.push(found);
            }
        }
        if !extracted_qualities.is_empty() {
            working = quality_re.replace_all(&working, " ").into_owned();
        }

        let source_re = re!(
            r"(?i)(?:^|\s)(source:(mini4k|alist|115|115api|115sheet|qqsheet|knaben|solidtorrents|bitsearch|bt4g|limetorrents|seedhub|torrentclaw|watchsomuch|torrentela)|(mini4k|alist|115api|knaben|solidtorrents))(?:\s|$)"
        );
        while let Some(c) = source_re.captures(&working) {
            let span = c.get(1).unwrap();
            let name = c
                .get(2)
                .or_else(|| c.get(3))
                .map(|m| m.as_str().to_lowercase())
                .unwrap_or_default();
            if extracted_source.is_none()
                && (explicit_source.is_empty() || explicit_source == "All")
            {
                extracted_source = Some(name);
            }
            working = squash(&format!(
                "{} {}",
                &working[..span.start()],
                &working[span.end()..]
            ));
        }

        working = re!(r"\(\s*\)|\[\s*\]|\u{3010}\s*\u{3011}|\u{ff08}\s*\u{ff09}")
            .replace_all(&working, " ")
            .into_owned();
        working = squash(&working);
        if requested_release_year.is_none() {
            requested_release_year = re!(r"\((19[0-9]{2}|20[0-9]{2})\)\s*$")
                .captures(&working)
                .and_then(|c| c[1].parse().ok());
        }
    }

    let title_with_year = working;

    let clean_query = squash(&re!(r"\s*\((?:19|20)[0-9]{2}\)\s*$").replace(&title_with_year, ""));
    ParsedQuery {
        title_with_year,
        clean_query,
        requested_release_year,
        extracted_qualities,
        extracted_source,
    }
}

#[derive(Clone, Debug)]
pub struct SearchParams {
    pub query: String,
    pub category: String,
    pub source: String,
    pub sort_by: String,
    pub order: String,
    pub limit: i64,
    pub offset: i64,
    pub timeframe: String,
    pub title_aliases: Vec<String>,
    pub filter_options: Option<Value>,
    pub(crate) parsed: Option<ParsedQuery>,
}

pub fn cjk_detect(text: &str) -> bool {
    re!(r"[\u{3400}-\u{4dbf}\u{4e00}-\u{9fff}\u{f900}-\u{faff}\u{3040}-\u{30ff}\u{ac00}-\u{d7af}]")
        .is_match(text)
}

pub fn segment_cjk_text(text: &str) -> String {
    re!(r"[\u{3400}-\u{4dbf}\u{4e00}-\u{9fff}\u{f900}-\u{faff}\u{3040}-\u{30ff}\u{ac00}-\u{d7af}]")
        .replace_all(text, " $0 ")
        .into_owned()
}

fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

pub fn build_fts_word(word: &str, use_cjk_index: bool) -> String {
    if re!(r"(?i)^[a-z0-9]{1,3}$|^[0-9]+$").is_match(word) {
        return quote(word);
    }
    if !use_cjk_index || !cjk_detect(word) {
        return format!("{}*", quote(word));
    }
    let phrase = squash(&segment_cjk_text(word));
    if phrase.is_empty() {
        format!("{}*", quote(word))
    } else {
        quote(&phrase)
    }
}

pub fn like_param(value: &str) -> String {
    let mut out = String::from("%");
    for c in value.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

pub fn canonicalize_category(value: &str) -> String {
    let raw = value.trim();
    if raw.is_empty() {
        return raw.to_string();
    }
    let key = re!(r"[\s_-]+")
        .replace_all(&raw.to_lowercase(), " ")
        .into_owned();
    match key.as_str() {
        "all" => "All",
        "movie" | "movies" => "Movies",
        "tv" | "tv show" | "tv shows" | "tvshow" | "tvshows" | "shows" | "series" => "TV Shows",
        "general" => "General",
        _ => raw,
    }
    .to_string()
}

pub fn canonicalize_timeframe(value: &str) -> String {
    let raw = value.trim();
    if raw.is_empty() {
        return "All".into();
    }
    match raw.to_lowercase().as_str() {
        "all" => "All".into(),
        "24h" => "24h".into(),
        "1w" => "1w".into(),
        "1m" => "1m".into(),
        _ => raw.to_string(),
    }
}

fn is_ascii_only(text: &str) -> bool {
    text.is_ascii()
}

fn alnum_runs(text: &str) -> Vec<String> {
    re!(r"(?i)[a-z0-9]+")
        .find_iter(text)
        .map(|m| m.as_str().to_string())
        .collect()
}

fn drop_apostrophes(text: &str) -> String {
    re!(r"['\u{2018}\u{2019}\u{02bc}`\u{00b4}]")
        .replace_all(text, "")
        .into_owned()
}

struct Builder {
    use_cjk_index: bool,
}

impl Builder {
    fn fts_query(&self, text: &str) -> String {
        let acronym = alnum_runs(text);
        if is_ascii_only(text) && acronym.len() >= 2 && acronym.iter().all(|w| w.len() == 1) {
            return format!("\"{}\"", acronym.join(" "));
        }
        text.split(' ')
            .filter(|w| !w.is_empty())
            .map(|w| build_fts_word(w, self.use_cjk_index))
            .collect::<Vec<_>>()
            .join(" AND ")
    }

    fn text_variants(&self, text: &str) -> Vec<String> {
        let mut variants: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut add = |value: String| {
            let cleaned = squash(&value);
            let key = cleaned.to_lowercase();
            if cleaned.is_empty() || !seen.insert(key) {
                return;
            }
            variants.push(cleaned);
        };
        let raw = strip_accents(text).trim().to_string();
        add(raw.clone());
        for alternative in crate::engine::native_shared::matching::title_variants(&raw) {
            add(alternative);
        }
        let letters = alnum_runs(&raw);
        if is_ascii_only(&raw)
            && letters.len() >= 2
            && letters.iter().any(|w| w.len() == 1)
            && letters.concat().len() >= 3
        {
            add(letters.concat());
        }
        add(re!(r"(?i)\s+part\s+(?:one|1|i)$")
            .replace(&raw, "")
            .into_owned());
        add(raw.replace('&', " and "));
        add(re!(r"(?i)(?-u:\b)and(?-u:\b)")
            .replace_all(&raw, " & ")
            .into_owned());
        let punct = |s: &str| {
            re!(r"[^\p{L}\p{M}\p{N}_]+")
                .replace_all(&re!(r#"['"`]"#).replace_all(s, " "), " ")
                .into_owned()
        };
        add(punct(&raw.replace('&', " and ")));
        add(punct(
            &re!(r"(?i)(?-u:\b)and(?-u:\b)")
                .replace_all(&raw, " ")
                .replace('&', " "),
        ));

        let article_free = squash(&punct(
            &re!(r"(?i)(?-u:\b)(the|a|an)(?-u:\b)").replace_all(&raw, " "),
        ));
        if !article_free.is_empty() && article_free.split(' ').count() >= 2 {
            add(article_free);
        }

        let apos_free = drop_apostrophes(&raw);
        if apos_free != raw {
            add(punct(&apos_free.replace('&', " and ")));
            add(punct(
                &re!(r"(?i)\s+part\s+(?:one|1|i)$").replace(&apos_free, ""),
            ));
            add(punct(
                &re!(r"(?i)(?-u:\b)and(?-u:\b)")
                    .replace_all(&apos_free, " ")
                    .replace('&', " "),
            ));
            let apos_article_free = squash(&punct(
                &re!(r"(?i)(?-u:\b)(the|a|an)(?-u:\b)").replace_all(&apos_free, " "),
            ));
            if !apos_article_free.is_empty() && apos_article_free.split(' ').count() >= 2 {
                add(apos_article_free);
            }
        }
        variants
    }

    fn query_variants(&self, text: &str) -> String {
        let mut unique: Vec<String> = Vec::new();
        for q in self
            .text_variants(text)
            .into_iter()
            .map(|v| self.fts_query(&v))
            .filter(|q| !q.is_empty())
        {
            if !unique.contains(&q) {
                unique.push(q);
            }
        }
        match unique.len() {
            0 => String::new(),
            1 => unique.remove(0),
            _ => format!("({})", unique.join(" OR ")),
        }
    }
}

fn latin_title_like_tokens(text: &str) -> Vec<String> {
    const IGNORED: &[&str] = &[
        "season", "seasons", "episode", "episodes", "ep", "1080p", "2160p", "4320p", "720p",
        "480p", "4k", "8k", "web", "webdl", "webrip", "bluray", "blu", "ray", "remux", "hdtv",
    ];
    let lower = text.to_lowercase().replace('&', " and ");
    let lower = re!(r#"[''`"]"#).replace_all(&lower, " ");
    let mut out: Vec<String> = Vec::new();
    for token in re!(r"[^a-z0-9]+").split(&lower) {
        if token.len() >= 2
            && !IGNORED.contains(&token)
            && !re!(r"^(?:19|20)[0-9]{2}$").is_match(token)
            && !re!(r"^s[0-9]+(?:e[0-9]+)?$").is_match(token)
            && !re!(r"^e[0-9]+$").is_match(token)
            && !out.iter().any(|t| t == token)
        {
            out.push(token.to_string());
        }
    }
    out.truncate(8);
    out
}

fn roman_variant(text: &str) -> String {
    re!(r"(?-u:\b)(2|3|4|5|6|7|8|9|10)(?-u:\b)")
        .replace_all(text, |c: &regex::Captures| {
            match &c[1] {
                "2" => "ii",
                "3" => "iii",
                "4" => "iv",
                "5" => "v",
                "6" => "vi",
                "7" => "vii",
                "8" => "viii",
                "9" => "ix",
                _ => "x",
            }
            .to_string()
        })
        .into_owned()
}

#[derive(Default)]
struct ScanCancellation {
    cancelled: AtomicBool,
    active: parking_lot::Mutex<Option<rusqlite::InterruptHandle>>,
}

impl ScanCancellation {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(handle) = self.active.lock().as_ref() {
            handle.interrupt();
        }
    }

    fn register<'a>(
        self: &Arc<Self>,
        connection: &'a rusqlite::Connection,
    ) -> rusqlite::Result<Option<ScanRegistration<'a>>> {
        let mut active = self.active.lock();
        if self.is_cancelled() {
            return Ok(None);
        }

        let cancellation = self.clone();
        connection.progress_handler(1000, Some(move || cancellation.is_cancelled()))?;
        *active = Some(connection.get_interrupt_handle());
        Ok(Some(ScanRegistration {
            connection,
            cancellation: self.clone(),
        }))
    }
}

struct ScanRegistration<'a> {
    connection: &'a rusqlite::Connection,
    cancellation: Arc<ScanCancellation>,
}

impl Drop for ScanRegistration<'_> {
    fn drop(&mut self) {
        let mut active = self.cancellation.active.lock();

        let removed = self.connection.progress_handler(0, None::<fn() -> bool>);
        debug_assert!(
            removed.is_ok(),
            "scan progress handler cleanup failed: {removed:?}"
        );
        active.take();
    }
}

const HYDRATE_BATCH: usize = 500;

pub(crate) struct OrderedScan {
    requests: tokio::sync::mpsc::Sender<usize>,
    chunks: tokio::sync::mpsc::Receiver<Result<Vec<Row>, String>>,
    cancellation: Arc<ScanCancellation>,
    max_rows: usize,
}

impl Drop for OrderedScan {
    fn drop(&mut self) {
        self.cancellation.cancel();
        self.chunks.close();
    }
}

impl OrderedScan {
    pub(crate) async fn open(
        engine: &Shared,
        db: &std::sync::Arc<crate::engine::db::Db>,
        params: &SearchParams,
        max_rows: i64,
    ) -> Result<OrderedScan, String> {
        let (mut sql, mut data_params) = build_search_query(engine, db, params).await?;
        sql.push_str(" LIMIT ?");
        data_params.push(json!(max_rows.max(0)));
        Ok(Self::start(db, sql, data_params, max_rows.max(0) as usize))
    }

    fn start(
        db: &Arc<crate::engine::db::Db>,
        sql: String,
        data_params: Vec<Value>,
        max_rows: usize,
    ) -> Self {
        let (requests, mut demand) = tokio::sync::mpsc::channel(1);
        let (replies, chunks) = tokio::sync::mpsc::channel(1);
        let cancellation = Arc::new(ScanCancellation::default());
        let cancelled = cancellation.clone();
        let reader = db.clone();
        tokio::spawn(async move {
            let Some(first) = demand.recv().await else {
                return;
            };
            if cancelled.is_cancelled() {
                return;
            }
            let output = replies.clone();
            let result = reader
                .read(move |connection| {
                    read_ordered_chunks(
                        connection,
                        &sql,
                        &data_params,
                        max_rows,
                        first,
                        &mut demand,
                        &output,
                        &cancelled,
                    )
                })
                .await;
            if let Err(message) = result {
                let _ = replies.send(Err(message)).await;
            }
        });
        Self {
            requests,
            chunks,
            cancellation,
            max_rows,
        }
    }

    pub(crate) async fn next_chunk(&mut self, count: i64) -> Result<Vec<Row>, String> {
        let count = (count.max(0) as usize).min(self.max_rows);
        if count == 0 {
            return Ok(Vec::new());
        }

        let _ = self.requests.send(count).await;
        self.chunks.recv().await.unwrap_or_else(|| Ok(Vec::new()))
    }
}

#[allow(clippy::too_many_arguments)]
fn read_ordered_chunks(
    connection: &rusqlite::Connection,
    sql: &str,
    data_params: &[Value],
    max_rows: usize,
    first: usize,
    demand: &mut tokio::sync::mpsc::Receiver<usize>,
    output: &tokio::sync::mpsc::Sender<Result<Vec<Row>, String>>,
    cancellation: &Arc<ScanCancellation>,
) -> rusqlite::Result<()> {
    if cancellation.is_cancelled() {
        return Ok(());
    }
    let transaction = connection.unchecked_transaction()?;

    let Some(_registration) = cancellation.register(connection)? else {
        return Ok(());
    };
    if cancellation.is_cancelled() {
        return Ok(());
    }
    let mut statement = transaction.prepare(sql)?;
    let ranked = statement.column_count() == 2;
    let values: Vec<rusqlite::types::Value> =
        data_params.iter().map(crate::engine::db::to_sql).collect();
    let mut candidates = statement.query(rusqlite::params_from_iter(values.iter()))?;
    let mut remaining = max_rows;
    let mut requested = first;
    loop {
        if cancellation.is_cancelled() || output.is_closed() {
            return Ok(());
        }
        let count = requested.min(remaining);
        let mut items = Vec::with_capacity(count);
        let mut exhausted = false;
        while items.len() < count {
            let mut batch = Vec::with_capacity(HYDRATE_BATCH.min(count - items.len()));
            for _ in 0..HYDRATE_BATCH.min(count - items.len()) {
                if cancellation.is_cancelled() {
                    return Ok(());
                }
                let Some(row) = candidates.next()? else {
                    exhausted = true;
                    break;
                };
                let id = row.get::<_, i64>(0)?;
                let rank = if ranked {
                    Some(crate::engine::db::from_sql(row.get_ref(1)?))
                } else {
                    None
                };
                batch.push((id, rank));
            }
            if batch.is_empty() {
                break;
            }
            remaining -= batch.len();
            items.extend(hydrate_candidates(&transaction, batch)?);
        }
        if cancellation.is_cancelled() || output.blocking_send(Ok(items)).is_err() {
            return Ok(());
        }
        if exhausted || remaining == 0 {
            return Ok(());
        }
        let Some(next) = demand.blocking_recv() else {
            return Ok(());
        };
        requested = next;
    }
}

fn hydrate_candidates(
    connection: &rusqlite::Connection,
    candidates: Vec<(i64, Option<Value>)>,
) -> rusqlite::Result<Vec<Row>> {
    let ids: Vec<Value> = candidates.iter().map(|(id, _)| json!(id)).collect();
    let sql = format!(
        "SELECT * FROM torrents WHERE id IN ({})",
        vec!["?"; ids.len()].join(",")
    );
    let rows = crate::engine::db::query_rows(connection, &sql, &ids)?;
    let mut by_id: std::collections::HashMap<i64, Row> = rows
        .into_iter()
        .map(|row| (row["id"].as_i64().unwrap(), row))
        .collect();
    let mut items = Vec::with_capacity(candidates.len());

    for (id, rank) in candidates {
        let mut row = by_id
            .remove(&id)
            .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        if let Some(rank) = rank {
            row.insert("bm25_rank".into(), rank);
        }
        items.push(row);
    }
    super::links::attach_alternative_links_on(connection, &mut items)?;
    Ok(items)
}

async fn build_search_query(
    engine: &Shared,
    db: &std::sync::Arc<crate::engine::db::Db>,
    params: &SearchParams,
) -> Result<(String, Vec<Value>), String> {
    let parsed = params
        .parsed
        .clone()
        .unwrap_or_else(|| parse_query_operators(&params.query, &params.source));
    let category = canonicalize_category(&params.category);
    let timeframe = canonicalize_timeframe(&params.timeframe);
    db.ready().await?;
    let has_cjk_input = cjk_detect(&parsed.clean_query);
    let translated = params
        .filter_options
        .as_ref()
        .and_then(|o| o["translation"]["translated"].as_str())
        .map(str::to_owned);
    let use_cjk_index = (has_cjk_input
        || translated.as_deref().is_some_and(cjk_detect)
        || params.title_aliases.iter().any(|title| cjk_detect(title)))
        && db.cjk_fts_ready.load(Ordering::SeqCst);
    let fts_table = if use_cjk_index {
        "torrents_cjk_fts"
    } else {
        "torrents_fts"
    };
    let builder = Builder { use_cjk_index };

    let mut sql;
    let mut sql_params: Vec<Value> = Vec::new();
    let mut order_params: Vec<Value> = Vec::new();
    let sources = parsed.sources(&params.source);
    let mut translated_release_year: Option<i64> = None;
    let requested_release_year = parsed.requested_release_year;
    let mut original_latin_query: Option<String> = None;
    let mut zh_title_like_tokens: Vec<String> = Vec::new();
    let clean_query = parsed.clean_query.as_str();

    let mut cjk_literal_tokens: Vec<String> = Vec::new();
    if use_cjk_index {
        for word in clean_query.split(' ') {
            if !word.is_empty() && cjk_detect(word) && !cjk_literal_tokens.iter().any(|w| w == word)
            {
                cjk_literal_tokens.push(word.to_string());
            }
        }
        cjk_literal_tokens.truncate(4);
    }

    if !clean_query.is_empty() {
        sql = format!("SELECT t.id, f.rank as bm25_rank FROM {fts_table} f JOIN torrents t ON f.rowid = t.id WHERE f.title MATCH ?");
        let mut fts_query = builder.query_variants(clean_query);
        let mut aliases: Vec<String> = Vec::new();
        for alias in &params.title_aliases {
            if !alias.trim().is_empty() && !aliases.contains(alias) {
                aliases.push(alias.clone());
            }
        }
        // Keep the bounded FTS expression representative of the selected title.
        aliases.sort_by_key(|s| !(cjk_detect(s) || s.is_ascii()));
        aliases.truncate(24);

        let mut alias_queries: Vec<String> = Vec::new();
        for alias in &aliases {
            let stripped = strip_accents(alias);
            let mut candidates = vec![Some(stripped.clone()), {
                let apos_free = drop_apostrophes(&stripped);
                (apos_free != stripped).then_some(apos_free)
            }];
            candidates.extend(
                crate::engine::native_shared::matching::title_variants(alias)
                    .into_iter()
                    .map(Some),
            );
            for candidate in candidates.into_iter().flatten() {
                let words: Vec<&str> = re!(r"[\p{L}\p{M}\p{N}]+")
                    .find_iter(&candidate)
                    .map(|m| m.as_str())
                    .collect();
                if words.concat().encode_utf16().count() < 2 {
                    continue;
                }
                let joined = words.join(" ");
                let text = if use_cjk_index {
                    segment_cjk_text(&joined)
                } else {
                    joined
                };
                let quoted = quote(&text);
                if alias_queries.len() < 48 && !alias_queries.contains(&quoted) {
                    alias_queries.push(quoted);
                }
            }
        }
        if !alias_queries.is_empty() {
            let mut parts = Vec::new();
            if !fts_query.is_empty() {
                parts.push(fts_query.clone());
            }
            parts.extend(alias_queries);
            fts_query = format!("({})", parts.join(" OR "));
        }
        let roman = roman_variant(clean_query);
        if roman != clean_query {
            let roman_query = builder.query_variants(&roman);
            if !roman_query.is_empty() {
                fts_query = format!("({fts_query} OR {roman_query})");
            }
        }
        // The route already resolved the exact identity. Never consult an
        // unqualified title cache for another version of the same work.
        let translation = if params.filter_options.is_some() {
            translated
        } else if has_cjk_input {
            translate::english_translation(engine, clean_query).await
        } else {
            translate::chinese_translation(engine, clean_query).await
        };
        if has_cjk_input {
            if let Some(en) = translation {
                let en_query = builder.query_variants(&en);
                if !en_query.is_empty() {
                    fts_query = format!("({fts_query} OR {en_query})");
                    log(format!(
                        "[Database] Smart Search: Chinese→English \"{clean_query}\" -> \"{en}\""
                    ));
                }
            }
        } else if let Some(zh) = translation {
            translated_release_year = requested_release_year.or_else(|| {
                if let Some(options) = &params.filter_options {
                    let year = &options["exactPickMeta"]["year"];
                    year.as_i64().or_else(|| year.as_str()?.parse::<i64>().ok())
                } else {
                    translate::translation_year(clean_query)
                }
            });
            original_latin_query = Some(clean_query.to_lowercase());

            let mut candidates = vec![zh.clone()];
            let digitless = squash(&re!(r"[0-9０-９]+").replace_all(&zh, " "));
            if !digitless.is_empty() && digitless != zh {
                candidates.push(digitless.clone());
            }
            let base = if digitless.is_empty() {
                zh.clone()
            } else {
                digitless.clone()
            };
            for segment in
                re!(r"[^\u{3400}-\u{9fff}\u{3040}-\u{30ff}\u{ac00}-\u{d7af}]+").split(&base)
            {
                if segment.chars().count() >= 2
                    && !zh_title_like_tokens.iter().any(|s| s == segment)
                {
                    zh_title_like_tokens.push(segment.to_string());
                }
            }
            zh_title_like_tokens.truncate(6);
            let mut zh_queries: Vec<String> = Vec::new();
            for candidate in &candidates {
                let q = builder.query_variants(candidate);
                if !q.is_empty() {
                    zh_queries.push(q);
                }
                let spaced =
                    re!(r"([\u{4e00}-\u{9fff}])([a-zA-Z0-9])").replace_all(candidate, "$1 $2");
                let spaced = re!(r"([a-zA-Z0-9])([\u{4e00}-\u{9fff}])")
                    .replace_all(&spaced, "$1 $2")
                    .into_owned();
                if &spaced != candidate {
                    let q = builder.query_variants(&spaced);
                    if !q.is_empty() {
                        zh_queries.push(q);
                    }
                }
            }
            let mut unique: Vec<String> = Vec::new();
            for q in zh_queries {
                if !unique.contains(&q) {
                    unique.push(q);
                }
            }
            if !unique.is_empty() {
                fts_query = format!("({fts_query} OR {})", unique.join(" OR "));
            }
            log(format!(
                "[Database] Smart Search: English→Chinese \"{clean_query}\" -> \"{zh}\""
            ));
        }
        sql_params.push(json!(fts_query));
    } else {
        sql = String::from("SELECT t.id FROM torrents t WHERE 1=1");
    }

    // Never merge old, unowned private rows with public search evidence.
    let scope = crate::engine::credentials::alist_scope(engine);
    sql.push_str(" AND (((COALESCE(t.alist_path,'')='' OR (t.alist_path GLOB 'seedhub:[0-9]*' AND substr(t.alist_path,9) NOT GLOB '*[^0-9]*' AND instr(','||replace(t.source,' ','')||',',',SeedHub,')>0)) AND COALESCE(t.source,'') NOT LIKE '%alist%' AND COALESCE(t.magnet_link,'') NOT LIKE 'pending:alist:%' AND COALESCE(t.magnet_link,'') NOT LIKE '/%') OR (t.source='AList' AND t.alist_path GLOB ? AND t.magnet_link='pending:alist:'||t.alist_path))");
    sql_params.push(json!(if scope.is_empty() {
        "disabled".to_owned()
    } else {
        format!("{scope}:*")
    }));
    for quality in &parsed.extracted_qualities {
        let spellings = quality_spellings(quality.as_str());
        sql.push_str(&format!(
            " AND ({})",
            vec!["t.title LIKE ? ESCAPE '\\'"; spellings.len()].join(" OR ")
        ));
        sql_params.extend(spellings.iter().map(|s| json!(like_param(s))));
    }
    if !sources.is_empty() {
        let patterns: Vec<Value> = sources.iter().map(|s| json!(like_param(s))).collect();
        sql.push_str(&format!(
            " AND ({}",
            vec!["t.source LIKE ? ESCAPE '\\'"; sources.len()].join(" OR ")
        ));
        sql_params.extend_from_slice(&patterns);
        if db.has_alt_magnets() {
            let matches = vec!["a.source LIKE ? ESCAPE '\\'"; sources.len()].join(" OR ");
            sql.push_str(&format!(" OR EXISTS (SELECT 1 FROM torrent_alt_magnets a WHERE a.torrent_id=t.id AND ({matches}))"));
            sql_params.extend(patterns);
        }
        sql.push(')');
    }
    if !category.is_empty() && category != "All" {
        sql.push_str(" AND t.category = ?");
        sql_params.push(json!(category));
    }
    if let (Some(year), Some(latin)) = (translated_release_year, &original_latin_query) {
        if params.title_aliases.is_empty() && params.filter_options.is_none() {
            let latin_tokens = latin_title_like_tokens(latin);

            let mut zh_clause = String::new();
            let mut zh_params = Vec::new();
            if !zh_title_like_tokens.is_empty() {
                zh_clause = format!(
                    " OR ({})",
                    vec!["t.title LIKE ? ESCAPE '\\'"; zh_title_like_tokens.len()].join(" AND ")
                );
                zh_params.extend(zh_title_like_tokens.iter().map(|t| json!(like_param(t))));
            }

            let window = [year - 1, year, year + 1];
            let year_clause = format!(
                "t.release_year IN (?,?,?) OR {}",
                ["t.title LIKE ? ESCAPE '\\'"; 3].join(" OR ")
            );
            let mut year_params: Vec<Value> = window.iter().map(|y| json!(y)).collect();
            year_params.extend(window.iter().map(|y| json!(like_param(&y.to_string()))));
            if !latin_tokens.is_empty() {
                let latin_clause =
                    vec!["LOWER(t.title) LIKE ? ESCAPE '\\'"; latin_tokens.len()].join(" AND ");
                sql.push_str(&format!(
                    " AND (({latin_clause}) OR {year_clause}{zh_clause})"
                ));
                sql_params.extend(latin_tokens.iter().map(|t| json!(like_param(t))));
            } else {
                sql.push_str(&format!(
                    " AND (LOWER(t.title) LIKE ? ESCAPE '\\' OR {year_clause}{zh_clause})"
                ));
                sql_params.push(json!(like_param(latin)));
            }
            sql_params.extend(year_params);
            sql_params.extend(zh_params);
        }
    }
    if timeframe != "All" {
        let now = crate::engine::search::util::now_ms();
        let limit = match timeframe.as_str() {
            "24h" => Some(now - 24 * 60 * 60 * 1000),
            "1w" => Some(now - 7 * 24 * 60 * 60 * 1000),
            "1m" => Some(now - 30 * 24 * 60 * 60 * 1000),
            _ => None,
        };
        if let Some(limit) = limit {
            sql.push_str(" AND t.published_date >= ?");
            sql_params.push(json!(crate::engine::search::util::iso(limit)));
        }
    }
    if !clean_query.is_empty() && params.sort_by == "seeders" {
        let relevance = if params.order.to_uppercase() == "ASC" {
            "DESC"
        } else {
            "ASC"
        };
        let tie = if relevance == "ASC" { "DESC" } else { "ASC" };
        if use_cjk_index && !cjk_literal_tokens.is_empty() {
            let typed = vec!["t.title LIKE ? ESCAPE '\\'"; cjk_literal_tokens.len()].join(" AND ");
            order_params.extend(cjk_literal_tokens.iter().map(|t| json!(like_param(t))));
            sql.push_str(&format!(" ORDER BY CASE WHEN {typed} THEN 0 ELSE 1 END {relevance}, (f.rank * 100) - IFNULL(t.release_year, 1970) {relevance}, t.seeders {tie}"));
        } else {
            sql.push_str(&format!(" ORDER BY (f.rank * 100) - IFNULL(t.release_year, 1970) {relevance}, t.seeders {tie}"));
        }
    } else {
        let allowed = [
            "seeders",
            "leechers",
            "size_bytes",
            "published_date",
            "title",
        ];
        let sort = if allowed.contains(&params.sort_by.as_str()) {
            params.sort_by.as_str()
        } else {
            "seeders"
        };
        let order = if params.order.to_uppercase() == "ASC" {
            "ASC"
        } else {
            "DESC"
        };
        sql.push_str(&format!(" ORDER BY t.{sort} {order}"));
    }
    // Equal sizes or scores must keep their relative order across window refreshes.
    sql.push_str(", t.id ASC");
    let mut data_params = sql_params;
    data_params.extend(order_params);
    Ok((sql, data_params))
}
