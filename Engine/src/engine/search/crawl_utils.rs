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

pub fn magnet_btih(value: &str) -> Option<String> {
    tbot_native_shared::resources::identity::magnet_hashes(value)?.btih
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
    tbot_native_shared::resources::identity::normalize_btih(trimmed)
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
    for m in re!(r#"(?i)magnet:\?[^"'\s<>]+"#).find_iter(html) {
        if let Some(hash) = magnet_btih(&m.as_str().replace("&amp;", "&")) {
            if !out.contains(&hash) {
                out.push(hash);
            }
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
        let direct = magnet
            .get(..7)
            .is_some_and(|head| head.eq_ignore_ascii_case("magnet:"));
        if direct && source != magnet && magnet_btih(&magnet).as_ref() != Some(&h) {
            continue;
        }
        if !seen.insert(h.clone()) {
            continue;
        }
        r.insert("info_hash".into(), json!(h));
        if !direct {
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

pub const MAX_METADATA_BYTES: usize = 16 * 1024 * 1024;
pub fn parse_bencode(buffer: &[u8]) -> CrawlResult<Bencode> {
    if buffer.len() > MAX_METADATA_BYTES {
        return Err(CrawlError::new("Metadata exceeds the size limit"));
    }
    let mut offset = 0;
    let mut nodes = 0;
    let value = read_next(buffer, &mut offset, 0, &mut nodes)?;
    if offset != buffer.len() {
        return Err(CrawlError::new("Trailing bencode data"));
    }
    Ok(value)
}

fn read_next(
    buffer: &[u8],
    offset: &mut usize,
    depth: usize,
    nodes: &mut usize,
) -> CrawlResult<Bencode> {
    *nodes += 1;
    if depth > 64 || *nodes > 250_000 {
        return Err(CrawlError::new("Metadata exceeds structural limits"));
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
            let bytes = &buffer[*offset..end];
            let digits = bytes.strip_prefix(b"-").unwrap_or(bytes);
            if digits.is_empty()
                || digits.len() > 19
                || !digits.iter().all(u8::is_ascii_digit)
                || (digits[0] == b'0' && bytes.len() > 1)
            {
                return Err(CrawlError::new("Invalid integer"));
            }
            let n = std::str::from_utf8(bytes)
                .ok()
                .and_then(|s| s.parse::<i64>().ok())
                .ok_or_else(|| CrawlError::new("Invalid integer"))?;
            *offset = end + 1;
            Ok(Bencode::Int(n))
        }
        b'l' => {
            *offset += 1;
            let mut list = Vec::new();
            while *buffer
                .get(*offset)
                .ok_or_else(|| CrawlError::new("Unexpected EOF"))?
                != b'e'
            {
                list.push(read_next(buffer, offset, depth + 1, nodes)?);
            }
            *offset += 1;
            Ok(Bencode::List(list))
        }
        b'd' => {
            *offset += 1;
            let mut dict = Vec::new();
            let mut keys = std::collections::HashSet::new();
            let mut info = None;
            while *buffer
                .get(*offset)
                .ok_or_else(|| CrawlError::new("Unexpected EOF"))?
                != b'e'
            {
                let key = match read_next(buffer, offset, depth + 1, nodes)? {
                    Bencode::Bytes(b) => b,
                    _ => return Err(CrawlError::new("Expected dictionary key")),
                };
                if !keys.insert(key.clone()) {
                    return Err(CrawlError::new("Duplicate dictionary key"));
                }
                let start = *offset;
                let value = read_next(buffer, offset, depth + 1, nodes)?;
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
            let digits = &buffer[*offset..colon];
            if digits.len() > 10
                || (digits.len() > 1 && digits[0] == b'0')
                || !digits.iter().all(u8::is_ascii_digit)
            {
                return Err(CrawlError::new("Invalid string length"));
            }
            let len = std::str::from_utf8(digits)
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or_else(|| CrawlError::new("Invalid string length"))?;
            *offset = colon + 1;
            let end = offset
                .checked_add(len)
                .filter(|end| *end <= buffer.len())
                .ok_or_else(|| CrawlError::new("Truncated byte string"))?;
            let value = buffer[*offset..end].to_vec();
            *offset = end;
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
}

// Hash the original byte range, including for hybrid metainfo, and extract
// file sizes from the same parse. Reject ambiguous or truncated layouts.
pub fn torrent_metadata(buffer: &[u8]) -> CrawlResult<(String, i64)> {
    let parsed = parse_bencode(buffer)?;
    let Bencode::Dict(_, Some((start, end))) = &parsed else {
        return Err(CrawlError::new("Missing torrent info"));
    };
    let info = parsed
        .get("info")
        .ok_or_else(|| CrawlError::new("Missing torrent info"))?;
    let invalid =
        || CrawlError::new("Invalid torrent file layout").code("TBOT_INVALID_SOURCE_BODY");
    if let Some(version) = info.get("meta version") {
        if !matches!(version, Bencode::Int(2)) || info.get("pieces").is_none() {
            return Err(CrawlError::new("Unsupported torrent metadata version.")
                .code("UNSUPPORTED_TORRENT_VERSION"));
        }
    }
    let size=match (info.get("length"),info.get("files")){
        (Some(Bencode::Int(n)),None) if *n>=0=>*n,
        (None,Some(Bencode::List(files))) if !files.is_empty()=>files.iter().try_fold(0i64,|total,file|{
            let Some(Bencode::Int(n))=file.get("length") else{return Err(invalid());};
            if *n<0 || !matches!(file.get("path"),Some(Bencode::List(parts)) if !parts.is_empty() && parts.iter().all(|part|matches!(part,Bencode::Bytes(v) if !v.is_empty()))) {return Err(invalid());}
            total.checked_add(*n).ok_or_else(invalid)
        })?,
        _=>return Err(invalid()),
    };
    let (Some(Bencode::Int(piece)), Some(Bencode::Bytes(pieces))) =
        (info.get("piece length"), info.get("pieces"))
    else {
        return Err(invalid());
    };
    if *piece <= 0
        || pieces.len() % 20 != 0
        || (size as u64).div_ceil(*piece as u64) != (pieces.len() / 20) as u64
        || !matches!(info.get("name"),Some(Bencode::Bytes(name)) if !name.is_empty())
    {
        return Err(invalid());
    }
    Ok((sha1_bytes_hex(&buffer[*start..*end]), size))
}

#[cfg(test)]
mod metadata_tests {
    use super::*;
    #[test]
    fn rejects_partial_and_ambiguous_values() {
        for input in [
            "9999:a",
            "01:a",
            "1x:a",
            "i2eX",
            "i+1e",
            "i-0e",
            "i00e",
            "i1.0e",
            "ie",
            "i9223372036854775808e",
            "di1e1:ae",
            "d1:ai1e1:ai2ee",
            "l1:a",
            "9999999999999999999999:",
        ] {
            assert!(parse_bencode(input.as_bytes()).is_err(), "{input}");
        }
        assert!(torrent_metadata(b"d4:infodee").is_err());
        let info = "d6:lengthi4e4:name1:a12:piece lengthi4e6:pieces20:01234567890123456789e";
        let raw = format!("d4:info{info}e");
        assert_eq!(
            torrent_metadata(raw.as_bytes()).unwrap(),
            (sha1_bytes_hex(info.as_bytes()), 4)
        );
        assert!(torrent_metadata(raw.replace("i4e4:", "i5e4:").as_bytes()).is_err());
    }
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
    let count = tasks.len();
    let mut results: Vec<Option<T>> = (0..count).map(|_| None).collect();
    let mut running = FuturesUnordered::new();
    let mut next_start = tokio::time::Instant::now();

    for (index, task) in tasks.into_iter().enumerate() {
        if !running.is_empty() && pace_ms > 0 {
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

        let first = futures::poll!(&mut fut);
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
    results.into_iter().flatten().collect()
}

#[cfg(test)]
mod magnet_tests {
    use super::*;
    #[test]
    fn btih_is_a_complete_field_not_a_substring() {
        let h = "f".repeat(40);
        let query = format!("magnet:?dn=test&xt=urn:btih:{h}");
        assert_eq!(magnet_btih(&query).as_ref(), Some(&h));
        assert_eq!(
            magnet_btih("magnet:?xt=urn:btih:ABCDEFGHIJKLMNOPQRSTUVWXYZ234567")
                .unwrap()
                .len(),
            40
        );
        assert_eq!(
            magnet_btih(&format!("{query}&xt=urn:btih:{h}")).as_ref(),
            Some(&h)
        );
        assert!(magnet_btih(&format!("{query}&xt=urn:btih:{}", "1".repeat(40))).is_none());
        for raw in [format!("{h}z"), "a".repeat(35), "a".repeat(41)] {
            assert!(magnet_btih(&format!("magnet:?xt=urn:btih:{raw}")).is_none());
        }
        assert!(magnet_btih(&format!("magnet:?dn=xt=urn:btih:{h}")).is_none());
    }
}
