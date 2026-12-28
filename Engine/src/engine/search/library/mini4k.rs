use super::{
    decode_basic_html_entities, extract_info_hash, extract_info_hash_blocking,
    format_title_spacing, js_sort_strings, normalize_release_title_for_dedupe, title_year,
};
use crate::engine::db::{execute, query_rows};
use crate::engine::search::task::{current_signal, throw_if_cancelled};
use crate::engine::search::util::{
    js_slice, js_string, json_num, nfkc, now_ms, number, number_or_zero, squash, str_or_empty,
    truthy, truthy_opt, Row,
};
use crate::engine::Shared;
use crate::log::log;
use crate::re;
use indexmap::{IndexMap, IndexSet};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

fn first_truthy<'a>(row: &'a Row, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().filter_map(|k| row.get(*k)).find(|v| truthy(v))
}

pub fn normalize_smart_stack_feedback_key(row: &Row) -> String {
    let hash = str_or_empty(row.get("info_hash")).trim().to_lowercase();
    if !hash.is_empty() {
        return format!("hash:{hash}");
    }

    let title = normalize_release_title_for_dedupe(&str_or_empty(first_truthy(
        row,
        &["title", "clean_title"],
    )));
    let size_bytes = first_truthy(row, &["size_bytes", "sizeBytes"])
        .map(|v| number_or_zero(Some(v)))
        .unwrap_or(0.0);

    let size_bucket = if size_bytes > 0.0 {
        (size_bytes / 1073741824.0 + 0.5).floor() as i64
    } else {
        0
    };
    if !title.is_empty() && size_bucket != 0 {
        return format!("release:{title}|{size_bucket}");
    }
    if !title.is_empty() {
        return format!("title:{title}");
    }

    match first_truthy(row, &["torrent_id", "id"]) {
        Some(id) => format!("id:{}", js_string(Some(id))),
        None => String::new(),
    }
}

pub fn normalize_subject_url(subject_url: &str) -> String {
    let value = subject_url.trim();
    if value.is_empty() {
        return String::new();
    }
    let absolute = if value.starts_with("http") {
        value.to_string()
    } else {
        format!(
            "https://mini4k.io{}{value}",
            if value.starts_with('/') { "" } else { "/" }
        )
    };
    let base = absolute
        .split('?')
        .next()
        .unwrap_or("")
        .split('#')
        .next()
        .unwrap_or("");
    base.strip_suffix('/').unwrap_or(base).to_string()
}

pub fn normalize_subject_title(value: &str) -> String {
    let text = nfkc(&format_title_spacing(&decode_basic_html_entities(value))).to_lowercase();
    let text = re!(r"[\u{2018}\u{2019}\u{201c}\u{201d}]").replace_all(&text, "'");
    let text = re!(r#"[._+\-/:,;!@#%^&*()|\[\]{}"'`~?<>\\]+"#).replace_all(&text, " ");
    squash(&text)
}

pub fn subject_key(
    subject_title: &str,
    release_year: Option<&Value>,
    subject_type: &str,
) -> String {
    let title = squash(
        &re!(r"(?-u:\b)(?:19|20)[0-9]{2}(?-u:\b)")
            .replace_all(&normalize_subject_title(subject_title), " "),
    );
    let year = match release_year {
        Some(v) if truthy(v) => js_string(Some(v)),
        _ => String::new(),
    };
    let kind = subject_type.to_lowercase().trim().to_string();
    [title, year, kind]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("|")
}

pub fn torrent_path(value: &str) -> String {
    let text = value.trim();
    if text.is_empty() {
        return String::new();
    }
    if let Some(m) = re!(r"(?i)^pending:mini4k:(/torrents/[0-9]+)").captures(text) {
        return m[1].to_string();
    }
    if let Some(m) = re!(r"(?i)https?://mini4k\.io(/torrents/[0-9]+)").captures(text) {
        return m[1].to_string();
    }
    re!(r"(?i)(/torrents/[0-9]+)")
        .captures(text)
        .map(|m| m[1].to_string())
        .unwrap_or_default()
}

fn trimmed_or_null(value: &str) -> Value {
    let t = value.trim();
    if t.is_empty() {
        Value::Null
    } else {
        json!(t)
    }
}

fn write_subject_torrents(
    connection: &Connection,
    subject: &Row,
    torrents: &[Row],
    cancelled: &dyn Fn() -> Option<String>,
) -> Result<usize, String> {
    let sql_err = |e: rusqlite::Error| e.to_string();
    let subject_url = normalize_subject_url(&str_or_empty(first_truthy(
        subject,
        &["subject_url", "subjectUrl", "url"],
    )));
    let subject_title = decode_basic_html_entities(
        str_or_empty(first_truthy(
            subject,
            &["subject_title", "subjectTitle", "title"],
        ))
        .trim(),
    );
    if subject_url.is_empty() || subject_title.is_empty() || torrents.is_empty() {
        return Ok(0);
    }

    let subject_type = str_or_empty(first_truthy(
        subject,
        &["subject_type", "subjectType", "type"],
    ))
    .trim()
    .to_string();

    let year_value = first_truthy(subject, &["release_year", "releaseYear"])
        .map(|v| number(Some(v)))
        .unwrap_or(f64::NAN);
    let release_year = if year_value.is_finite() {
        json_num(year_value)
    } else {
        title_year(&subject_title)
            .map(Value::from)
            .unwrap_or(Value::Null)
    };
    let key = subject_key(&subject_title, Some(&release_year), &subject_type);

    execute(
        connection,
        "
        INSERT INTO mini4k_subjects (
          subject_url,
          subject_key,
          subject_title,
          subject_type,
          release_year,
          updated_at
        ) VALUES (?, ?, ?, ?, ?, CURRENT_TIMESTAMP)
        ON CONFLICT(subject_url) DO UPDATE SET
          subject_key = excluded.subject_key,
          subject_title = excluded.subject_title,
          subject_type = excluded.subject_type,
          release_year = excluded.release_year,
          updated_at = CURRENT_TIMESTAMP
      ",
        &[
            json!(subject_url),
            json!(key),
            json!(js_slice(&subject_title, 500)),
            trimmed_or_null(&subject_type),
            release_year,
        ],
    )
    .map_err(sql_err)?;

    let mut saved = 0;
    for torrent in torrents {
        if let Some(message) = cancelled() {
            return Err(message);
        }
        let title = decode_basic_html_entities(str_or_empty(torrent.get("title")).trim());
        if title.is_empty() {
            continue;
        }
        let hash_source = match torrent.get("info_hash").filter(|v| truthy(v)) {
            Some(v) => js_string(Some(v)),
            None => extract_info_hash_blocking(&str_or_empty(torrent.get("magnet_link")))
                .map_err(sql_err)?
                .unwrap_or_default(),
        };
        let info_hash = trimmed_or_null(&hash_source.trim().to_lowercase());
        let magnet_link = trimmed_or_null(&str_or_empty(torrent.get("magnet_link")));
        let path_source = match first_truthy(torrent, &["torrent_path", "torrentPath"]) {
            Some(v) => js_string(Some(v)),
            None => torrent_path(magnet_link.as_str().unwrap_or("")),
        };
        let path = trimmed_or_null(&path_source);
        let mut key_row = Row::new();
        key_row.insert("title".into(), json!(title));
        key_row.insert(
            "clean_title".into(),
            torrent.get("clean_title").cloned().unwrap_or(Value::Null),
        );
        key_row.insert("info_hash".into(), info_hash.clone());
        key_row.insert(
            "size_bytes".into(),
            torrent.get("size_bytes").cloned().unwrap_or(Value::Null),
        );
        key_row.insert(
            "sizeBytes".into(),
            torrent.get("sizeBytes").cloned().unwrap_or(Value::Null),
        );
        let title_key = normalize_smart_stack_feedback_key(&key_row);
        if title_key.is_empty() {
            continue;
        }

        let existing = if let Some(hash) = info_hash.as_str() {
            query_rows(
                connection,
                "SELECT id FROM torrents WHERE info_hash = ?",
                &[json!(hash)],
            )
            .map_err(sql_err)?
            .into_iter()
            .next()
        } else if let Some(p) = path.as_str() {
            query_rows(
                connection,
                "SELECT id FROM torrents WHERE magnet_link = ? OR magnet_link = ?",
                &[json!(format!("pending:mini4k:{p}")), json!(p)],
            )
            .map_err(sql_err)?
            .into_iter()
            .next()
        } else {
            None
        };
        let torrent_id = existing
            .as_ref()
            .and_then(|r| r.get("id"))
            .filter(|v| truthy(v))
            .or_else(|| torrent.get("id").filter(|v| truthy(v)))
            .cloned()
            .unwrap_or(Value::Null);

        execute(
            connection,
            "
          INSERT INTO mini4k_subject_torrents (
            subject_url,
            torrent_id,
            info_hash,
            magnet_link,
            torrent_path,
            title,
            title_key,
            updated_at
          ) VALUES (?, ?, ?, ?, ?, ?, ?, CURRENT_TIMESTAMP)
          ON CONFLICT(subject_url, title_key) DO UPDATE SET
            torrent_id = COALESCE(excluded.torrent_id, mini4k_subject_torrents.torrent_id),
            info_hash = COALESCE(excluded.info_hash, mini4k_subject_torrents.info_hash),
            magnet_link = COALESCE(excluded.magnet_link, mini4k_subject_torrents.magnet_link),
            torrent_path = COALESCE(excluded.torrent_path, mini4k_subject_torrents.torrent_path),
            title = excluded.title,
            updated_at = CURRENT_TIMESTAMP
        ",
            &[
                json!(subject_url),
                torrent_id,
                info_hash,
                magnet_link,
                path,
                json!(js_slice(&title, 1000)),
                json!(title_key),
            ],
        )
        .map_err(sql_err)?;
        saved += 1;
    }
    Ok(saved)
}

pub async fn save_subject_torrents_batch(
    engine: &Shared,
    entries: Vec<(Row, Vec<Row>)>,
) -> Result<usize, String> {
    throw_if_cancelled().map_err(|e| e.message)?;
    let jobs: Vec<(Row, Vec<Row>)> = entries
        .into_iter()
        .filter(|(_, torrents)| !torrents.is_empty())
        .collect();
    if jobs.is_empty() {
        return Ok(0);
    }

    let signal = current_signal();
    engine
        .db
        .write(move |connection| {
            let cancelled = || {
                signal
                    .as_ref()
                    .filter(|s| s.aborted())
                    .map(|s| s.reason().message)
            };
            let transaction = rusqlite::Transaction::new_unchecked(
                connection,
                rusqlite::TransactionBehavior::Immediate,
            )?;
            let run = |sql: &str| transaction.execute_batch(sql);
            let mut saved = 0;
            let mut first_err: Option<String> = None;
            for (subject, torrents) in &jobs {
                if let Some(message) = cancelled() {
                    return Ok(Err(message));
                }
                run("SAVEPOINT mini4k_subject")?;
                match write_subject_torrents(&transaction, subject, torrents, &cancelled) {
                    Ok(count) => {
                        saved += count;
                        run("RELEASE SAVEPOINT mini4k_subject")?;
                    }
                    Err(message) => {
                        let _ = run("ROLLBACK TO SAVEPOINT mini4k_subject")
                            .and_then(|_| run("RELEASE SAVEPOINT mini4k_subject"));
                        log(format!("[DB] Mini4k subject mapping failed: {message}"));
                        if first_err.is_none() {
                            first_err = Some(message);
                        }
                    }
                }
            }
            if let Some(message) = cancelled() {
                return Ok(Err(message));
            }
            transaction.commit()?;
            if let (Some(message), 0) = (first_err, saved) {
                return Ok(Err(message));
            }
            Ok(Ok(saved))
        })
        .await?
}

pub async fn teacher_hints(engine: &Shared, torrents: &[Row]) -> Result<Vec<Row>, String> {
    if torrents.is_empty() {
        return Ok(Vec::new());
    }

    let mut hashes: IndexSet<String> = IndexSet::new();
    let mut paths: IndexSet<String> = IndexSet::new();
    let mut title_keys: IndexSet<String> = IndexSet::new();
    for torrent in torrents {
        let hash_source = match torrent.get("info_hash").filter(|v| truthy(v)) {
            Some(v) => js_string(Some(v)),
            None => extract_info_hash(&str_or_empty(torrent.get("magnet_link")))
                .await
                .unwrap_or_default(),
        };
        let hash = hash_source.trim().to_lowercase();
        if !hash.is_empty() {
            hashes.insert(hash);
        }
        let path = torrent_path(&str_or_empty(first_truthy(
            torrent,
            &["torrent_path", "magnet_link"],
        )));
        if !path.is_empty() {
            paths.insert(path);
        }
        let title_key = normalize_smart_stack_feedback_key(torrent);
        if !title_key.is_empty() {
            title_keys.insert(title_key);
        }
    }

    let mut clauses = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    for (column, set) in [
        ("info_hash", &hashes),
        ("torrent_path", &paths),
        ("title_key", &title_keys),
    ] {
        if !set.is_empty() {
            clauses.push(format!(
                "mst.{column} IN ({})",
                vec!["?"; set.len()].join(",")
            ));
            params.extend(set.iter().map(|v| json!(v)));
        }
    }
    if clauses.is_empty() {
        return Ok(Vec::new());
    }

    let sql = format!(
        "
    SELECT
      mst.title_key,
      mst.info_hash,
      mst.torrent_path,
      mst.title,
      ms.subject_url,
      ms.subject_key,
      ms.subject_title,
      ms.subject_type,
      ms.release_year
    FROM mini4k_subject_torrents mst
    JOIN mini4k_subjects ms ON ms.subject_url = mst.subject_url
    WHERE {}
    ORDER BY ms.updated_at DESC, mst.updated_at DESC
  ",
        clauses
            .iter()
            .map(|c| format!("({c})"))
            .collect::<Vec<_>>()
            .join(" OR ")
    );
    engine.db.all(&sql, params).await
}

const STACK_PATTERN_CACHE_TTL: i64 = 10 * 60 * 1000;

struct PatternCache(Mutex<IndexMap<String, (i64, Vec<Value>)>>);

static NOISE_TOKENS: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    [
        "1080p",
        "2160p",
        "4320p",
        "720p",
        "480p",
        "576p",
        "4k",
        "8k",
        "uhd",
        "fhd",
        "hd",
        "sd",
        "bluray",
        "blu",
        "ray",
        "bdrip",
        "brrip",
        "bdremux",
        "bdmv",
        "bd25",
        "bd50",
        "bd66",
        "bd100",
        "web",
        "webdl",
        "web-dl",
        "webrip",
        "web-rip",
        "hdtv",
        "hdcam",
        "hdrip",
        "dvdrip",
        "dvd",
        "remux",
        "encode",
        "hevc",
        "x265",
        "x264",
        "h265",
        "h264",
        "avc",
        "mpeg2",
        "xvid",
        "divx",
        "av1",
        "vp9",
        "hdr",
        "hdr10",
        "hdr10plus",
        "hlg",
        "dv",
        "dovi",
        "dolby",
        "atmos",
        "truehd",
        "dtshd",
        "dts",
        "ddp",
        "eac3",
        "ac3",
        "aac",
        "flac",
        "mp3",
        "opus",
        "pcm",
        "lpcm",
        "10bit",
        "8bit",
        "12bit",
        "proper",
        "repack",
        "internal",
        "limited",
        "extended",
        "theatrical",
        "unrated",
        "directors",
        "director",
        "cut",
        "hybrid",
        "imax",
        "multi",
        "dual",
        "dub",
        "dubbed",
        "sub",
        "subs",
        "subbed",
        "multisub",
        "multiaudio",
        "eng",
        "english",
        "chi",
        "chinese",
        "mandarin",
        "cantonese",
        "jpn",
        "japanese",
        "kor",
        "korean",
        "rus",
        "russian",
        "fra",
        "french",
        "truefrench",
        "ger",
        "german",
        "ita",
        "italian",
        "spa",
        "spanish",
        "latino",
        "hindi",
        "mkv",
        "mp4",
        "avi",
        "iso",
        "ts",
        "m2ts",
        "mov",
        "wmv",
        "flv",
        "rmvb",
        "yts",
        "yify",
        "eztv",
        "rartv",
        "rarbg",
        "fgt",
        "ntb",
        "ion10",
        "cmrg",
        "tigole",
        "qxr",
        "ctrlhd",
        "framestor",
        "evo",
        "tgx",
        "galaxyrg",
        "galaxy",
        "smurf",
        "pignus",
        "integrum",
        "nbdy",
        "lama",
        "c1nem4",
        "mkvcage",
        "bhdstudio",
        "w4nk3r",
        "subsplease",
        "kaizoku",
    ]
    .into_iter()
    .collect()
});
const WEAK_WORDS: &[&str] = &[
    "the", "a", "an", "of", "and", "or", "to", "in", "on", "for", "with", "from", "by",
];
static GENERIC_TITLE_TOKENS: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    WEAK_WORDS
        .iter()
        .copied()
        .chain([
            "movie",
            "film",
            "part",
            "pt",
            "vol",
            "volume",
            "edition",
            "version",
            "cut",
            "remaster",
            "remastered",
            "extended",
            "theatrical",
            "unrated",
            "uncut",
            "directors",
            "director",
            "imax",
            "complete",
            "collection",
        ])
        .collect()
});
const RELATED_WORK_TOKENS: &[&str] = &[
    "documentary",
    "docu",
    "making",
    "behind",
    "special",
    "featurette",
    "interview",
    "concert",
    "story",
    "real",
    "true",
    "war",
    "atomic",
    "bomb",
    "seat",
];

fn is_weak(token: &str) -> bool {
    WEAK_WORDS.contains(&token)
}

fn is_hard_extra(token: &str) -> bool {
    !GENERIC_TITLE_TOKENS.contains(token) && !NOISE_TOKENS.contains(token)
}

fn pattern_years(value: &str) -> Vec<i64> {
    let mut years: Vec<i64> = Vec::new();
    for m in re!(r"(?-u:\b)(?:19|20)[0-9]{2}(?-u:\b)").find_iter(value) {
        if let Ok(year) = m.as_str().parse::<i64>() {
            if !years.contains(&year) {
                years.push(year);
            }
        }
    }
    years
}

fn pattern_latin_tokens(value: &str, keep_noise: bool) -> Vec<String> {
    let text = normalize_subject_title(value).replace('&', " and ");
    let mut tokens: Vec<String> = Vec::new();
    for m in re!(r"[a-z0-9]+").find_iter(&text) {
        let token = m.as_str();
        if token.len() < 2 {
            continue;
        }
        if re!(r"^(?:19|20)[0-9]{2}$").is_match(token) {
            continue;
        }
        if re!(r"^s[0-9]+(?:e[0-9]+)?$").is_match(token) || re!(r"^e[0-9]+$").is_match(token) {
            continue;
        }
        if !keep_noise && NOISE_TOKENS.contains(token) {
            continue;
        }
        if !tokens.iter().any(|t| t == token) {
            tokens.push(token.to_string());
        }
    }
    tokens
}

fn pattern_search_tokens(value: &str) -> Vec<String> {
    let tokens = pattern_latin_tokens(value, false);
    let strong: Vec<String> = tokens.iter().filter(|t| !is_weak(t)).cloned().collect();
    let mut chosen = if strong.is_empty() { tokens } else { strong };
    chosen.truncate(6);
    chosen
}

fn strip_trailing_s(token: &str) -> &str {
    token.strip_suffix('s').unwrap_or(token)
}

fn pattern_token_matches(query_token: &str, subject_token: &str, allow_soft: bool) -> bool {
    if query_token.is_empty() || subject_token.is_empty() {
        return false;
    }
    if query_token == subject_token {
        return true;
    }
    if !allow_soft || query_token.len() <= 3 || subject_token.len() <= 3 {
        return false;
    }
    subject_token == format!("{query_token}s")
        || query_token == format!("{subject_token}s")
        || subject_token == strip_trailing_s(query_token)
        || query_token == strip_trailing_s(subject_token)
}

struct Variant {
    tokens: Vec<String>,
    cjk_segments: Vec<String>,
}

fn pattern_variant_matches_subject(
    variant: &Variant,
    subject_title: &str,
    context_tokens: &[String],
) -> bool {
    let subject_norm = normalize_subject_title(subject_title);
    let subject_tokens = pattern_search_tokens(subject_title);
    let query_tokens: Vec<&String> = variant.tokens.iter().filter(|t| !t.is_empty()).collect();
    let query_token_set: HashSet<&str> = query_tokens.iter().map(|t| t.as_str()).collect();
    let context: IndexSet<&str> = context_tokens
        .iter()
        .filter(|t| !t.is_empty())
        .map(String::as_str)
        .collect();

    let cjk_segments: Vec<&String> = variant
        .cjk_segments
        .iter()
        .filter(|s| !s.is_empty())
        .collect();
    let cjk_match = !cjk_segments.is_empty()
        && cjk_segments
            .iter()
            .all(|segment| subject_norm.contains(&normalize_subject_title(segment)));

    let matches_context = |token: &str| {
        context
            .iter()
            .any(|c| pattern_token_matches(c, token, true))
    };
    let subject_has_context_token =
        !context.is_empty() && subject_tokens.iter().any(|t| matches_context(t));
    let context_hard_extras: Vec<&String> = if subject_has_context_token {
        subject_tokens
            .iter()
            .filter(|t| !matches_context(t) && is_hard_extra(t))
            .collect()
    } else {
        Vec::new()
    };

    if !query_tokens.is_empty() {
        let single_query_token = query_tokens.len() == 1;
        let all_query_tokens_match = query_tokens.iter().all(|token| {
            subject_tokens
                .iter()
                .any(|s| pattern_token_matches(token, s, !single_query_token))
        });
        if !all_query_tokens_match {
            return cjk_match;
        }

        let hard_extras: Vec<&String> = subject_tokens
            .iter()
            .filter(|t| !query_token_set.contains(t.as_str()) && is_hard_extra(t))
            .collect();

        if single_query_token && query_tokens[0].len() <= 3 && !hard_extras.is_empty() {
            return cjk_match;
        }
        if hard_extras
            .iter()
            .any(|t| RELATED_WORK_TOKENS.contains(&t.as_str()))
        {
            return cjk_match;
        }
        return true;
    }

    if cjk_match
        && context_hard_extras
            .iter()
            .any(|t| RELATED_WORK_TOKENS.contains(&t.as_str()))
    {
        return false;
    }
    cjk_match
}

fn pattern_cjk_segments(value: &str) -> Vec<String> {
    let text = nfkc(&decode_basic_html_entities(value));
    let mut segments: Vec<String> = Vec::new();
    for m in re!(r"[\u{3400}-\u{9fff}\u{f900}-\u{faff}]{2,}").find_iter(&text) {
        if !segments.iter().any(|s| s == m.as_str()) {
            segments.push(m.as_str().to_string());
        }
    }
    segments.truncate(4);
    segments
}

fn pattern_title_norm(value: &str) -> String {
    squash(
        &re!(r"(?-u:\b)(?:19|20)[0-9]{2}(?-u:\b)")
            .replace_all(&normalize_subject_title(value), " "),
    )
}

fn cache_set(cache: &PatternCache, key: String, data: Vec<Value>) {
    let mut map = cache.0.lock();

    map.insert(key, (now_ms(), data));
    if map.len() > 80 {
        map.shift_remove_index(0);
    }
}

struct Merged {
    row: Row,
    subject_urls: Vec<Value>,
    combined_release_count: f64,
    primary_release_count: f64,
}

pub async fn smart_stack_patterns(
    engine: &Shared,
    query: &str,
    translation_info: Option<&Value>,
) -> Result<Vec<Value>, String> {
    let info = |key: &str| translation_info.and_then(|t| t.get(key));
    let mut query_texts: Vec<String> = Vec::new();
    for text in [
        query.to_string(),
        str_or_empty(info("original")),
        str_or_empty(info("translated")),
    ] {
        let text = text.trim().to_string();
        if !text.is_empty() && !query_texts.contains(&text) {
            query_texts.push(text);
        }
    }
    if query_texts.is_empty() {
        return Ok(Vec::new());
    }

    let mut query_years: Vec<i64> = Vec::new();
    for text in &query_texts {
        for year in pattern_years(text) {
            if !query_years.contains(&year) {
                query_years.push(year);
            }
        }
    }
    let mut q: Vec<String> = query_texts
        .iter()
        .map(|t| normalize_subject_title(t))
        .collect();
    js_sort_strings(&mut q);

    let mut y = query_years.clone();
    y.sort_by_key(|year| year.to_string());
    let cache_key = json!({ "q": q, "y": y }).to_string();
    let cache = engine.ext(|| PatternCache(Mutex::new(IndexMap::new())));
    if let Some((ts, data)) = cache.0.lock().get(&cache_key) {
        if now_ms() - ts < STACK_PATTERN_CACHE_TTL {
            return Ok(data.clone());
        }
    }

    let variants: Vec<Variant> = query_texts
        .iter()
        .map(|text| Variant {
            tokens: pattern_search_tokens(text),
            cjk_segments: pattern_cjk_segments(text),
        })
        .filter(|v| !v.tokens.is_empty() || !v.cjk_segments.is_empty())
        .collect();

    let has_strong_text = variants.iter().any(|v| {
        !v.cjk_segments.is_empty() || v.tokens.iter().any(|t| t.len() >= 4) || v.tokens.len() >= 2
    });
    if query_years.is_empty() && !has_strong_text {
        cache_set(&cache, cache_key, Vec::new());
        return Ok(Vec::new());
    }

    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    for variant in &variants {
        let tokens: Vec<&String> = variant.tokens.iter().take(5).collect();
        if !tokens.is_empty() {
            clauses.push(format!(
                "({})",
                vec!["LOWER(ms.subject_title) LIKE ?"; tokens.len()].join(" AND ")
            ));
            params.extend(tokens.iter().map(|t| json!(format!("%{t}%"))));
        }
        if !variant.cjk_segments.is_empty() {
            clauses.push(format!(
                "({})",
                vec!["ms.subject_title LIKE ?"; variant.cjk_segments.len()].join(" AND ")
            ));
            params.extend(variant.cjk_segments.iter().map(|s| json!(format!("%{s}%"))));
        }
    }

    if clauses.is_empty() {
        cache_set(&cache, cache_key, Vec::new());
        return Ok(Vec::new());
    }

    let mut sql = format!(
        "
    SELECT
      ms.subject_url,
      ms.subject_key,
      ms.subject_title,
      ms.subject_type,
      ms.release_year,
      COUNT(mst.id) AS release_count,
      MAX(ms.updated_at) AS updated_at
    FROM mini4k_subjects ms
    JOIN mini4k_subject_torrents mst ON mst.subject_url = ms.subject_url
    WHERE ({})
  ",
        clauses.join(" OR ")
    );
    if !query_years.is_empty() {
        let mut years: Vec<i64> = Vec::new();
        for year in query_years.iter().take(3) {
            for candidate in [year - 1, *year, year + 1] {
                if !years.contains(&candidate) {
                    years.push(candidate);
                }
            }
        }
        sql += &format!(
            " AND (ms.release_year IN ({}) OR {})",
            vec!["?"; years.len()].join(","),
            vec!["ms.subject_title LIKE ?"; years.len()].join(" OR ")
        );
        params.extend(years.iter().map(|y| json!(y)));
        params.extend(years.iter().map(|y| json!(format!("%{y}%"))));
    }
    sql += "
    GROUP BY ms.subject_url
    HAVING release_count >= 2
    ORDER BY release_count DESC, updated_at DESC
    LIMIT 12
  ";

    let subjects = engine.db.all(&sql, params).await?;
    if subjects.is_empty() {
        cache_set(&cache, cache_key, Vec::new());
        return Ok(Vec::new());
    }

    let mut context_tokens: Vec<String> = Vec::new();
    for token in variants.iter().flat_map(|v| v.tokens.iter()) {
        if !context_tokens.contains(token) {
            context_tokens.push(token.clone());
        }
    }
    let title_of = |row: &Row| str_or_empty(row.get("subject_title"));
    let subjects: Vec<Row> = subjects
        .into_iter()
        .filter(|s| {
            variants
                .iter()
                .any(|v| pattern_variant_matches_subject(v, &title_of(s), &context_tokens))
        })
        .collect();
    if subjects.is_empty() {
        cache_set(&cache, cache_key, Vec::new());
        return Ok(Vec::new());
    }

    let mut merged: IndexMap<String, Merged> = IndexMap::new();
    for row in subjects {
        let strong_tokens: Vec<String> = pattern_search_tokens(&title_of(&row))
            .into_iter()
            .filter(|t| !is_weak(t))
            .collect();
        let type_key = str_or_empty(row.get("subject_type"))
            .to_lowercase()
            .trim()
            .to_string();
        let merge_key = if truthy_opt(row.get("release_year")) && !strong_tokens.is_empty() {
            format!(
                "{type_key}|{}|{}",
                js_string(row.get("release_year")),
                strong_tokens.join(" ")
            )
        } else {
            format!("url:{}", js_string(row.get("subject_url")))
        };
        let row_count = number_or_zero(row.get("release_count"));
        match merged.get_mut(&merge_key) {
            None => {
                let url = row.get("subject_url").cloned().unwrap_or(Value::Null);
                merged.insert(
                    merge_key,
                    Merged {
                        row,
                        subject_urls: vec![url],
                        combined_release_count: row_count,
                        primary_release_count: row_count,
                    },
                );
            }
            Some(existing) => {
                existing
                    .subject_urls
                    .push(row.get("subject_url").cloned().unwrap_or(Value::Null));
                existing.combined_release_count += row_count;
                let row_has_cjk = !pattern_cjk_segments(&title_of(&row)).is_empty();
                let existing_has_cjk = !pattern_cjk_segments(&title_of(&existing.row)).is_empty();
                if (!existing_has_cjk && row_has_cjk)
                    || (row_has_cjk == existing_has_cjk
                        && row_count > existing.primary_release_count)
                {
                    for key in [
                        "subject_url",
                        "subject_key",
                        "subject_title",
                        "subject_type",
                        "release_year",
                        "updated_at",
                    ] {
                        existing
                            .row
                            .insert(key.into(), row.get(key).cloned().unwrap_or(Value::Null));
                    }
                    existing.primary_release_count = row_count;
                }
            }
        }
    }

    let mut subjects: Vec<Merged> = merged.into_values().collect();
    for subject in &mut subjects {
        subject.row.insert(
            "release_count".into(),
            json_num(subject.combined_release_count),
        );
    }

    subjects.sort_by(|a, b| {
        b.combined_release_count
            .partial_cmp(&a.combined_release_count)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    subjects.truncate(8);

    let subject_urls: Vec<Value> = subjects
        .iter()
        .flat_map(|s| s.subject_urls.iter().cloned())
        .filter(truthy)
        .collect();
    let release_rows = engine
        .db
        .all(
            &format!(
                "
    SELECT subject_url, title
    FROM mini4k_subject_torrents
    WHERE subject_url IN ({})
    ORDER BY updated_at DESC
  ",
                vec!["?"; subject_urls.len()].join(",")
            ),
            subject_urls,
        )
        .await?;
    let mut releases_by_subject: HashMap<String, Vec<String>> = HashMap::new();
    for row in release_rows {
        releases_by_subject
            .entry(js_string(row.get("subject_url")))
            .or_default()
            .push(str_or_empty(row.get("title")));
    }

    let multiple_candidate_subjects = subjects.len() > 1 && query_years.is_empty();
    let mut title_norm_counts: HashMap<String, IndexSet<i64>> = HashMap::new();
    for subject in &subjects {
        let norm = pattern_title_norm(&title_of(&subject.row));
        if norm.is_empty() {
            continue;
        }
        let entry = title_norm_counts.entry(norm).or_default();
        if truthy_opt(subject.row.get("release_year")) {
            entry.insert(number(subject.row.get("release_year")) as i64);
        }
    }

    let mut patterns: Vec<Value> = Vec::new();
    for subject in &subjects {
        let subject_title = title_of(&subject.row);
        let title_tokens = pattern_search_tokens(&subject_title);
        let cjk_segments = pattern_cjk_segments(&subject_title);
        if title_tokens.is_empty() && cjk_segments.is_empty() {
            continue;
        }

        let releases: Vec<&String> = subject
            .subject_urls
            .iter()
            .flat_map(|url| {
                releases_by_subject
                    .get(&js_string(Some(url)))
                    .into_iter()
                    .flatten()
            })
            .collect();
        if releases.len() < 2 {
            continue;
        }

        let subject_token_set: HashSet<String> = pattern_latin_tokens(&subject_title, true)
            .into_iter()
            .collect();
        let mut extra_counts: IndexMap<String, usize> = IndexMap::new();
        for title in &releases {
            for token in pattern_latin_tokens(title, true) {
                if subject_token_set.contains(&token) {
                    continue;
                }
                *extra_counts.entry(token).or_insert(0) += 1;
            }
        }

        let min_extra_count = 2usize.max((releases.len() as f64 * 0.18).ceil() as usize);
        let mut safe: Vec<(String, usize)> = extra_counts
            .into_iter()
            .filter(|(token, count)| {
                !title_tokens.contains(token)
                    && (NOISE_TOKENS.contains(token.as_str()) || *count >= min_extra_count)
            })
            .collect();
        safe.sort_by_key(|entry| std::cmp::Reverse(entry.1));
        let safe_extra_tokens: Vec<String> =
            safe.into_iter().take(80).map(|(token, _)| token).collect();

        let title_norm = pattern_title_norm(&subject_title);
        let same_norm_years = title_norm_counts
            .get(&title_norm)
            .map(|s| s.len())
            .unwrap_or(0);
        let ambiguous_same_title = query_years.is_empty() && same_norm_years > 1;
        let short_title =
            title_tokens.len() <= 1 && title_tokens.first().is_none_or(|t| t.len() <= 3);
        let requires_year = short_title || ambiguous_same_title || multiple_candidate_subjects;

        let field = |key: &str| subject.row.get(key).cloned().unwrap_or(Value::Null);
        patterns.push(json!({
            "subject_url": field("subject_url"),
            "subject_key": field("subject_key"),
            "subject_title": decode_basic_html_entities(&subject_title),
            "subject_type": field("subject_type"),
            "release_year": subject.row.get("release_year").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null),
            "release_count": releases.len(),
            "title_norm": title_norm,
            "title_tokens": title_tokens,
            "cjk_segments": cjk_segments,
            "safe_extra_tokens": safe_extra_tokens,
            "requires_year": requires_year,
            "allow_bilingual_stack": !requires_year || !query_years.is_empty(),
            "confidence": "mini4k-pattern"
        }));
    }

    patterns.truncate(8);
    cache_set(&cache, cache_key, patterns.clone());
    Ok(patterns)
}
