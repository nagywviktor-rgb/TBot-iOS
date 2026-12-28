pub mod links;
pub mod mini4k;
pub mod search;
pub mod translate;
pub mod write;

use super::util::number;
use crate::engine::shared;
use crate::re;
use serde_json::{json, Value};

pub fn js_blocking(path: &str, args: Value) -> rusqlite::Result<Value> {
    shared::call_blocking(path, args).map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))
}

pub fn extract_info_hash_blocking(magnet: &str) -> rusqlite::Result<Option<String>> {
    let keys = js_blocking(
        "release-identity.torrentKeys",
        json!([{ "magnet_link": magnet }]),
    )?;
    Ok(pick_hash(&keys))
}

pub async fn extract_info_hash(magnet: &str) -> Option<String> {
    let keys = shared::call(
        "release-identity.torrentKeys",
        json!([{ "magnet_link": magnet }]),
    )
    .await
    .ok()?;
    pick_hash(&keys)
}

fn pick_hash(keys: &Value) -> Option<String> {
    let keys: Vec<&str> = keys.as_array()?.iter().filter_map(Value::as_str).collect();
    keys.iter()
        .find(|k| k.starts_with("btih:"))
        .or_else(|| keys.iter().find(|k| k.starts_with("btmh:")))
        .map(|k| k[5..].to_string())
}

pub fn normalize_info_hash_blocking(value: Option<&Value>) -> rusqlite::Result<Option<String>> {
    let hash = match value {
        None | Some(Value::Null) => String::new(),
        Some(v) => super::util::js_string(Some(v)),
    }
    .trim()
    .to_lowercase();
    let normalized = js_blocking("release-identity.normalizeBtih", json!([hash]))?;
    let normalized = normalized.as_str().unwrap_or("").to_string();
    Ok(if !normalized.is_empty() {
        Some(normalized)
    } else if !hash.is_empty() {
        Some(hash)
    } else {
        None
    })
}

pub fn sanitize_magnet_link(value: Option<&Value>) -> Option<String> {
    let mut link = match value {
        None | Some(Value::Null) => String::new(),
        Some(v) => super::util::js_string(Some(v)),
    }
    .trim()
    .to_string();
    if link.is_empty() {
        return None;
    }

    const PREFIX: &[u8] = b"magnet:?";
    let bytes = link.as_bytes();
    let mut start = 0;
    while bytes.len() - start >= 2 * PREFIX.len()
        && bytes[start..start + PREFIX.len()].eq_ignore_ascii_case(PREFIX)
        && bytes[start + PREFIX.len()..start + 2 * PREFIX.len()].eq_ignore_ascii_case(PREFIX)
    {
        start += PREFIX.len();
    }
    if start > 0 {
        link = link[start..].to_string();
    }
    if re!(r"(?i)^magnet:").is_match(&link) {
        let usable = re!(r"(?-u:\b)urn:(?:btih:(?:[0-9a-fA-F]{40}|[A-Za-z2-7]{32})|btmh:1220[0-9a-fA-F]{64})(?-u:\b)")
            .is_match(&link)
            || link.split(['?', '&']).skip(1)
                .filter_map(super::util::decode_uri_component)
                .any(|param| re!(r"(?i-u)^xt=urn:(?:btih:(?:[0-9a-f]{40}|[a-z2-7]{32})|btmh:1220[0-9a-f]{64})$").is_match(&param));
        return usable.then_some(link);
    }
    re!(r"^(?:[a-zA-Z][a-zA-Z0-9+.-]*:|/)")
        .is_match(&link)
        .then_some(link)
}

pub const MAX_PLAUSIBLE_SIZE_BYTES: f64 = 100.0 * 1024.0 * 1024.0 * 1024.0 * 1024.0;
pub fn sanitize_size_bytes(size: f64) -> i64 {
    if !size.is_finite() || size <= 0.0 || size > MAX_PLAUSIBLE_SIZE_BYTES {
        return 0;
    }
    size.floor() as i64
}

pub fn sanitize_release_year(value: Option<&Value>) -> Option<i64> {
    let year = number(value);
    if !year.is_finite() || year.fract() != 0.0 {
        return None;
    }
    let max = chrono::Datelike::year(&chrono::Local::now()) as f64 + 1.0;
    if year < 1900.0 || year > max {
        return None;
    }
    Some(year as i64)
}

pub fn is_invalid_resolved_link(value: &str) -> bool {
    let text = value.trim();
    re!(r"(?i)^https?://mini4k\.(?:io|com)/user/login(?-u:\b)").is_match(text)
        || re!(r"(?i)(?:仅限\s*VIP|点击登录|VIP\s*ONLY|\*{4,})").is_match(text)
}

pub fn has_pending_prefix(link: &str) -> bool {
    link.as_bytes()
        .get(..8)
        .is_some_and(|head| head.eq_ignore_ascii_case(b"pending:"))
}

pub fn is_pending_link(link: &str) -> bool {
    !link.is_empty()
        && (has_pending_prefix(link) || link.starts_with('/') || is_invalid_resolved_link(link))
}

pub fn decode_basic_html_entities(value: &str) -> String {
    let s = re!(r"(?i)&quot;").replace_all(value, "\"");
    let s = re!(r"(?i)&apos;").replace_all(&s, "'");
    let s = re!(r"(?i)&#0*39;").replace_all(&s, "'");
    let s = re!(r"(?i)&#x0*27;").replace_all(&s, "'");
    let s = re!(r"&#([0-9]+);").replace_all(&s, |c: &regex::Captures| {
        c[1].parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .map(String::from)
            .unwrap_or_else(|| c[0].to_string())
    });
    let s = re!(r"(?i)&#x([0-9a-f]+);").replace_all(&s, |c: &regex::Captures| {
        u32::from_str_radix(&c[1], 16)
            .ok()
            .and_then(char::from_u32)
            .map(String::from)
            .unwrap_or_else(|| c[0].to_string())
    });
    re!(r"(?i)&amp;").replace_all(&s, "&").into_owned()
}

pub fn format_title_spacing(title: &str) -> String {
    if title.is_empty() {
        return String::new();
    }
    let s = re!(r"([一-鿿぀-ヿ가-힯])([a-zA-Z0-9])").replace_all(title, "$1 $2");
    re!(r"([a-zA-Z0-9])([一-鿿぀-ヿ가-힯])")
        .replace_all(&s, "$1 $2")
        .into_owned()
}

pub fn normalize_release_title_for_dedupe(title: &str) -> String {
    let s =
        super::util::nfkc(&format_title_spacing(&decode_basic_html_entities(title))).to_lowercase();
    let s = re!(r"【[^】]*】").replace_all(&s, " ");
    let s = re!(r"\[[^\]]*\]").replace_all(&s, " ");
    let s = re!(r"\([^)]*\)").replace_all(&s, " ");
    let s =
        re!(r"(?i)(?-u:\b)[0-9.]+\s*(?:kb|mb|gb|tb|kib|mib|gib|tib)(?-u:\b)").replace_all(&s, " ");
    let s = re!(r"[\u{2018}\u{2019}\u{201c}\u{201d}]").replace_all(&s, "'");
    let s = re!(r#"[._+\-/:,;!@#%^&*()|\[\]{}"'`~?<>\\]+"#).replace_all(&s, " ");
    super::util::squash(&s)
}

pub fn title_year(title: &str) -> Option<i64> {
    re!(r"(?-u:\b)(19[0-9]{2}|20[0-9]{2})(?-u:\b)")
        .captures(title)
        .and_then(|c| c[1].parse().ok())
}

pub fn fill_unclassified_years(connection: &rusqlite::Connection) -> rusqlite::Result<usize> {
    use crate::engine::db::{execute, query_rows};
    let (mut after, mut filled) = (0i64, 0usize);
    loop {
        let batch = query_rows(connection, "SELECT id, title FROM torrents WHERE release_company IS NULL AND id > ? ORDER BY id LIMIT 10000", &[json!(after)])?;
        let Some(last) = batch
            .last()
            .and_then(|r| r.get("id").and_then(Value::as_i64))
        else {
            return Ok(filled);
        };
        after = last;
        filled += batch.len();
        for row in &batch {
            let year = sanitize_release_year(Some(&json!(title_year(
                row.get("title").and_then(Value::as_str).unwrap_or("")
            ))));
            execute(
                connection,
                "UPDATE torrents SET release_year = ? WHERE id = ?",
                &[json!(year), row.get("id").cloned().unwrap_or(Value::Null)],
            )?;
        }
    }
}

pub fn js_sort_strings<T: AsRef<str>>(values: &mut [T]) {
    values.sort_by(|a, b| a.as_ref().encode_utf16().cmp(b.as_ref().encode_utf16()));
}

pub fn sorted_titles_json(titles: &Value) -> String {
    let mut list: Vec<&str> = titles
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    js_sort_strings(&mut list);
    serde_json::to_string(&list).unwrap_or_else(|_| "[]".into())
}
