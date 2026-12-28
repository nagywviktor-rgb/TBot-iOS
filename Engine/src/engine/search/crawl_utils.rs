use super::task::{CrawlError, CrawlResult};
use super::util::{encode_uri_component, parse_float, sha1_bytes_hex, Row};
use crate::re;
use serde_json::{json, Value};
use std::future::Future;
use std::time::Duration;

pub fn has_chinese_episode_marker(title: &str) -> bool {
    re!(r"第\s*[0-9零〇一二两三四五六七八九十百]+(?:\s*[-–—~至到]\s*[0-9零〇一二两三四五六七八九十百]+)?\s*集").is_match(title)
}

pub fn guess_category(title: &str) -> &'static str {
    if title.is_empty() {
        return "Movies";
    }

    let lower = title.to_lowercase();
    let lower = re!(r"(?-u:\b)[0-9]{3,4}\s*[x×]\s*[0-9]{3,4}(?-u:\b)").replace_all(&lower, " ");
    let lower = re!(r"[x×]26[45](?-u:\b)").replace_all(&lower, " ");
    let lower = re!(r"(?-u:\b)h\.?26[45](?-u:\b)").replace_all(&lower, " ");
    let t =
        re!(r"(?-u:\b)(480|576|720|1080|1440|2160|4320)\s*[pi]?(?-u:\b)").replace_all(&lower, " ");
    let tv = has_chinese_episode_marker(&t)
        || re!(r"(?i)(?-u:\b)s[0-9]+e[0-9]+(?-u:\b)").is_match(&t)
        || re!(r"(?i)s[0-9]+e[0-9]+").is_match(&t)
        || re!(r"(?i)(?-u:\b)season\s*[0-9]+").is_match(&t)
        || re!(r"(?i)(?-u:\b)[0-9]{1,2}x[0-9]{2}(?-u:\b)").is_match(&t)
        || re!(r"(?i)(?-u:\b|_)episodes?[\s._-]*[0-9]{1,4}(?-u:\b|_)").is_match(&t)
        || re!(r"(?i)(?-u:\b)episodes(?-u:\b)").is_match(&t)
        || re!(r"(?i)[\s._-]s[0-9]+[\s._-]").is_match(&t)
        || re!(r"(?i)(?-u:\b)s[0-9]{2,3}(?-u:\b)").is_match(&t)
        || re!(r"(?i)(?-u:\b)seasons?(?-u:\b)").is_match(&t)
        || re!(r"第[0-9一二三四五六七八九十]+季").is_match(&t)
        || re!(r"第[0-9一二三四五六七八九十]+期").is_match(&t)
        || re!(r"[全共][0-9一二三四五六七八九十]+集").is_match(&t)
        || re!(r"[0-9一二三四五六七八九十]+集全").is_match(&t)
        || re!(r"更新至[0-9一二三四五六七八九十]+集").is_match(&t)
        || re!(r"美剧|日剧|韩剧|英剧|泰剧|国产剧|港剧|台剧|新剧|海外剧|动画剧集").is_match(&t);
    if tv {
        "TV Shows"
    } else {
        "Movies"
    }
}

pub fn normalize_info_hash(value: &str) -> Option<String> {
    re!(r"[a-fA-F0-9]{40}")
        .find(value)
        .map(|m| m.as_str().to_lowercase())
}

pub fn base32_to_hex(b32: &str) -> Option<String> {
    let clean: String = b32
        .to_uppercase()
        .chars()
        .filter(|c| c.is_ascii_uppercase() || ('2'..='7').contains(c))
        .collect();
    if clean.len() != 32 {
        return None;
    }
    const ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let (mut bits, mut value) = (0u32, 0u64);
    let mut out = String::new();
    for ch in clean.chars() {
        value = (value << 5) | ALPHABET.find(ch).unwrap_or(0) as u64;
        bits += 5;
        if bits >= 8 {
            out.push_str(&format!("{:02x}", (value >> (bits - 8)) & 0xff));
            bits -= 8;
        }
    }
    Some(out)
}

pub fn magnet_btih(value: &str) -> Option<String> {
    if !value
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("magnet:")
    {
        return None;
    }
    let caps =
        re!(r"(?i)[?&]xt=urn:btih:([a-f0-9]{40}|[a-z2-7]{32})(?:[&#]|$)").captures(value.trim())?;
    let raw = &caps[1];
    if raw.len() == 40 {
        Some(raw.to_lowercase())
    } else {
        base32_to_hex(raw)
    }
}

fn standalone_info_hash(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if re!(r"^[a-fA-F0-9]{40}$").is_match(trimmed) {
        return Some(trimmed.to_lowercase());
    }
    if re!(r"^[A-Za-z2-7]{32}$").is_match(trimmed) {
        return base32_to_hex(trimmed);
    }
    None
}

pub fn extract_plausible_magnet_hash(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|head| head.eq_ignore_ascii_case(b"magnet:"))
    {
        return magnet_btih(trimmed);
    }
    standalone_info_hash(trimmed)
}

pub fn magnet_from_hash(hash: &str, title: &str) -> String {
    if hash.is_empty() {
        return String::new();
    }
    let name = if title.is_empty() { "torrent" } else { title };
    format!("magnet:?xt=urn:btih:{hash}&dn={}&tr=udp://tracker.opentrackr.org:1337/announce&tr=udp://tracker.openbittorrent.com:80/announce&tr=udp://tracker.coppersurfer.tk:6969/announce&tr=udp://open.demonii.com:1337/announce", encode_uri_component(name))
}

pub fn is_mini4k_login_html(bytes: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
    re!(r#"(?i)user-login-form|form_id["']?\s+value=["']user_login_form|<form[^>]+id=["']user-login-form"#).is_match(&head)
}

pub fn parse_size_to_bytes(text: &str) -> i64 {
    let text = text.replace(',', "");
    let Some(m) =
        re!(r"(?i)([0-9]+(?:\.[0-9]+)?)\s*(TiB|TB|GiB|GB|MiB|MB|KiB|KB|B)(?-u:\b)").captures(&text)
    else {
        return 0;
    };
    let n: f64 = m[1].parse().unwrap_or(0.0);
    (n * unit_bytes(&m[2].to_uppercase())).round() as i64
}

fn unit_bytes(unit: &str) -> f64 {
    match unit {
        "TIB" | "TB" => 1024f64.powi(4),
        "GIB" | "GB" => 1024f64.powi(3),
        "MIB" | "MB" => 1024f64.powi(2),
        "KIB" | "KB" => 1024.0,
        _ => 1.0,
    }
}

pub fn extract_magnet_hashes_from_html(html: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in re!(r#"magnet:\?xt=urn:btih:([a-fA-F0-9]{40}|[A-Za-z2-7]{32})[^"'\s<>]*"#)
        .captures_iter(html)
    {
        let raw = &m[1];
        let hash = if re!(r"^[a-fA-F0-9]{40}$").is_match(raw) {
            raw.to_lowercase()
        } else {
            base32_to_hex(raw).unwrap_or_else(|| raw.to_lowercase())
        };
        if !out.contains(&hash) {
            out.push(hash);
        }
    }
    out
}

pub fn dedupe_torrent_rows(rows: Vec<Row>) -> Vec<Row> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for mut r in rows {
        let magnet = r
            .get("magnet_link")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if super::library::has_pending_prefix(&magnet) {
            if seen.insert(magnet) {
                out.push(r);
            }
            continue;
        }
        let source = r
            .get("info_hash")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(magnet.clone());
        let Some(h) = extract_plausible_magnet_hash(&source) else {
            continue;
        };
        if !seen.insert(h.clone()) {
            continue;
        }
        r.insert("info_hash".into(), json!(h));
        if magnet.is_empty()
            || !magnet
                .as_bytes()
                .get(..7)
                .is_some_and(|head| head.eq_ignore_ascii_case(b"magnet:"))
        {
            let title = r
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            r.insert("magnet_link".into(), json!(magnet_from_hash(&h, &title)));
        }
        out.push(r);
    }
    out
}

pub fn parse_bugu_size(text: &str) -> (i64, String) {
    if let Some(m) =
        re!(r"(?i)(?:【|\[|\()?\s*([0-9.]+)\s*(GB|MB|KB|TB|G|M|K|T)(?-u:\b)").captures(text)
    {
        let val = parse_float(&m[1]).unwrap_or(f64::NAN);
        let unit = match m[2].to_uppercase().as_str() {
            "G" => "GB".to_string(),
            "M" => "MB".to_string(),
            "K" => "KB".to_string(),
            "T" => "TB".to_string(),
            other => other.to_string(),
        };
        let bytes = val * unit_bytes(&unit);
        let shown = if val.is_nan() {
            "NaN".to_string()
        } else {
            super::util::number_string(val)
        };
        let bytes = if bytes.is_nan() {
            0
        } else {
            bytes.round() as i64
        };
        return (bytes, format!("{shown} {unit}"));
    }
    (0, "Unknown".into())
}

#[derive(Debug)]
pub enum Bencode {
    Int(i64),
    Bytes(Vec<u8>),
    List(Vec<Bencode>),
    Dict(Vec<(Vec<u8>, Bencode)>, Option<(usize, usize)>),
}

pub fn parse_bencode(buffer: &[u8]) -> CrawlResult<Bencode> {
    let mut offset = 0;
    read_next(buffer, &mut offset, 0)
}

fn read_next(buffer: &[u8], offset: &mut usize, depth: usize) -> CrawlResult<Bencode> {
    if depth > 256 {
        return Err(CrawlError::new("Bencode nesting is too deep"));
    }
    let byte = *buffer
        .get(*offset)
        .ok_or_else(|| CrawlError::new("Unexpected EOF"))?;
    match byte {
        b'i' => {
            *offset += 1;
            let end = buffer[*offset..]
                .iter()
                .position(|b| *b == b'e')
                .ok_or_else(|| CrawlError::new("Unterminated integer"))?
                + *offset;
            let text = String::from_utf8_lossy(&buffer[*offset..end]).to_string();
            *offset = end + 1;
            Ok(Bencode::Int(super::util::parse_int(&text).unwrap_or(0)))
        }
        b'l' => {
            *offset += 1;
            let mut list = Vec::new();
            while *buffer
                .get(*offset)
                .ok_or_else(|| CrawlError::new("Unexpected EOF"))?
                != b'e'
            {
                list.push(read_next(buffer, offset, depth + 1)?);
            }
            *offset += 1;
            Ok(Bencode::List(list))
        }
        b'd' => {
            *offset += 1;
            let mut dict = Vec::new();
            let mut info = None;
            while *buffer
                .get(*offset)
                .ok_or_else(|| CrawlError::new("Unexpected EOF"))?
                != b'e'
            {
                let key = match read_next(buffer, offset, depth + 1)? {
                    Bencode::Bytes(b) => b,
                    Bencode::Int(i) => i.to_string().into_bytes(),
                    _ => Vec::new(),
                };
                let start = *offset;
                let value = read_next(buffer, offset, depth + 1)?;
                if key == b"info" {
                    info = Some((start, *offset));
                }
                dict.push((key, value));
            }
            *offset += 1;
            Ok(Bencode::Dict(dict, info))
        }
        b'0'..=b'9' => {
            let colon = buffer[*offset..]
                .iter()
                .position(|b| *b == b':')
                .ok_or_else(|| CrawlError::new("Invalid string length specifier"))?
                + *offset;
            let len = super::util::parse_int(&String::from_utf8_lossy(&buffer[*offset..colon]))
                .unwrap_or(0)
                .max(0) as usize;
            *offset = colon + 1;
            let end = (*offset + len).min(buffer.len());
            let value = buffer[*offset..end].to_vec();
            *offset += len;
            Ok(Bencode::Bytes(value))
        }
        other => Err(CrawlError::new(format!(
            "Invalid bencode character: {other}"
        ))),
    }
}

impl Bencode {
    fn get(&self, key: &str) -> Option<&Bencode> {
        match self {
            Bencode::Dict(entries, _) => entries
                .iter()
                .rev()
                .find(|(k, _)| k == key.as_bytes())
                .map(|(_, v)| v),
            _ => None,
        }
    }
    fn as_int(&self) -> i64 {
        match self {
            Bencode::Int(i) => *i,
            Bencode::Bytes(b) => super::util::parse_int(&String::from_utf8_lossy(b)).unwrap_or(0),
            _ => 0,
        }
    }
}

pub fn get_torrent_info_hash(buffer: &[u8]) -> CrawlResult<String> {
    match parse_bencode(buffer)? {
        parsed @ Bencode::Dict(_, Some((start, end))) => {
            let info = parsed
                .get("info")
                .filter(|info| matches!(info, Bencode::Dict(_, _)))
                .ok_or_else(|| CrawlError::new("No info dictionary found in torrent"))?;

            if let Some(version) = info.get("meta version") {
                let v1_pieces = matches!(info.get("pieces"), Some(Bencode::Bytes(pieces)) if pieces.len() % 20 == 0);
                let v1_layout = matches!(info.get("length"), Some(Bencode::Int(length)) if *length >= 0)
                    || matches!(info.get("files"), Some(Bencode::List(_)));
                if !matches!(version, Bencode::Int(2)) || !v1_pieces || !v1_layout {
                    return Err(CrawlError::new("This torrent uses an unsupported metadata version without a supported v1 download link.")
                        .code("UNSUPPORTED_TORRENT_VERSION"));
                }
            }
            Ok(sha1_bytes_hex(&buffer[start..end.min(buffer.len())]))
        }
        _ => Err(CrawlError::new("No info dictionary found in torrent")),
    }
}

pub fn get_torrent_content_size(buffer: &[u8]) -> i64 {
    let Ok(parsed) = parse_bencode(buffer) else {
        return 0;
    };
    let Some(info) = parsed.get("info") else {
        return 0;
    };
    if let Some(length) = info.get("length") {
        return length.as_int();
    }
    if let Some(Bencode::List(files)) = info.get("files") {
        return files
            .iter()
            .try_fold(0i64, |total, f| {
                total.checked_add(f.get("length").map(Bencode::as_int).unwrap_or(0).max(0))
            })
            .unwrap_or(0);
    }
    0
}

pub fn assert_torrent_payload(buffer: &[u8], content_type: &str, context: &str) -> CrawlResult<()> {
    if buffer.is_empty() {
        return Err(CrawlError::new(format!("{context} returned an empty file")));
    }
    let first = String::from_utf8_lossy(&buffer[..buffer.len().min(256)]);

    let first = first.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if content_type.to_lowercase().contains("text/html") || first.starts_with('<') {
        return Err(CrawlError::new(format!("{context} returned HTML instead of a .torrent file. The AList raw link may be expired, blocked, or pointing at a login/error page.")));
    }
    if buffer[0] != b'd' {
        return Err(CrawlError::new(format!(
            "{context} did not return a valid .torrent file"
        )));
    }
    Ok(())
}

pub async fn limit_concurrency_with_pacing<T, F, Fut>(
    tasks: Vec<F>,
    limit: usize,
    pace_ms: u64,
) -> Vec<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    use futures::stream::{FuturesUnordered, StreamExt};
    #[cfg(any())]
    let profile_started = std::time::Instant::now();
    let count = tasks.len();
    let mut results: Vec<Option<T>> = (0..count).map(|_| None).collect();
    let mut running = FuturesUnordered::new();
    let mut next_start = tokio::time::Instant::now();
    #[cfg(any())]
    let previous_pacing = std::env::var("TBOT_PACING_AUDIT_BASELINE").as_deref() == Ok("1");

    let previous_pacing = false;
    for (index, task) in tasks.into_iter().enumerate() {
        if !running.is_empty() && pace_ms > 0 {
            #[cfg(any())]
            let next_start = if previous_pacing {
                tokio::time::Instant::now() + Duration::from_millis(pace_ms)
            } else {
                next_start
            };
            let pause = tokio::time::sleep_until(next_start);
            tokio::pin!(pause);
            loop {
                tokio::select! {
                    _ = &mut pause => break,
                    Some((i, value)) = running.next(), if !running.is_empty() => { results[i] = Some(value); }
                }
            }
        }
        let mut fut = Box::pin(task());

        let first = if previous_pacing {
            std::task::Poll::Pending
        } else {
            futures::poll!(&mut fut)
        };
        next_start = tokio::time::Instant::now() + Duration::from_millis(pace_ms);
        match first {
            std::task::Poll::Ready(value) => results[index] = Some(value),
            std::task::Poll::Pending => running.push(async move { (index, fut.await) }),
        }
        if running.len() >= limit.max(1) {
            if let Some((i, value)) = running.next().await {
                results[i] = Some(value);
            }
        }
    }
    while let Some((i, value)) = running.next().await {
        results[i] = Some(value);
    }
    #[cfg(any())]
    if std::env::var("TBOT_LIVE_AUDIT_PROFILE").as_deref() == Ok("1") {
        eprintln!(
            "PACING tasks={count} limit={limit} paceMs={pace_ms} durationMs={}",
            profile_started.elapsed().as_millis()
        );
    }
    results.into_iter().flatten().collect()
}
