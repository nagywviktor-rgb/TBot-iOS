use super::safety::fail;
use super::{jsv, Abort, CloudError};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;

static MEDIA_EXT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\.(mkv|mp4|avi|rmvb|mov|ts|m2ts|wmv|flv|iso|m4v)$").unwrap());
static SPACE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[\s\x{3000}\x{feff}]+").unwrap());
static TOKEN: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[a-zA-Z]{4,}|[\x{4e00}-\x{9fff}]{2,}").unwrap());
static DIGITS: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[0-9]+$").unwrap());

pub fn normalize_name(value: &str) -> String {
    let s = MEDIA_EXT.replace(value, "");
    SPACE.replace_all(&s, "").to_lowercase()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub fid: String,
    pub name: Value,
}

pub async fn find_share_file<G, Fut>(
    mut get: G,
    share_code: &str,
    receive_code: &str,
    filename: &str,
    abort: &Abort,
    now: impl Fn() -> i64,
) -> Result<Found, CloudError>
where
    G: FnMut(Vec<(String, String)>, Duration) -> Fut,
    Fut: Future<Output = Result<Value, CloudError>>,
{
    let wanted = normalize_name(filename);
    if wanted.is_empty() {
        return Err(fail(
            "An exact filename is required to find this shared release.",
            400,
        ));
    }
    let deadline = now() + 20000;
    let mut tokens: Vec<&str> = TOKEN.find_iter(filename).map(|m| m.as_str()).collect();

    tokens.sort_by_key(|t| std::cmp::Reverse(t.encode_utf16().count()));
    let mut queries: Vec<String> = Vec::new();
    for q in [
        Some(filename.trim().to_string()),
        tokens.first().map(|s| s.to_string()),
    ]
    .into_iter()
    .flatten()
    {
        if !q.is_empty() && !queries.contains(&q) {
            queries.push(q);
        }
    }
    for query in queries {
        let mut candidates: Vec<Found> = Vec::new();
        let mut seen = HashSet::new();
        let (mut offset, mut total, mut complete) = (0f64, None::<f64>, false);
        for _page in 0..5 {
            abort.check()?;
            let remaining = deadline - now();
            if remaining <= 0 {
                return Err(fail(
                    "Finding this shared file took too long. No save was submitted.",
                    504,
                ));
            }
            let params = vec![
                ("share_code".into(), share_code.to_string()),
                ("receive_code".into(), receive_code.to_string()),
                ("search_value".into(), query.clone()),
                ("cid".into(), "0".into()),
                ("offset".into(), jsv::f64_to_string(offset)),
                ("limit".into(), "100".into()),
            ];
            let body = get(params, Duration::from_millis(remaining.min(12000) as u64)).await?;
            abort.check()?;
            let list = body
                .get("data")
                .and_then(|d| d.get("list"))
                .and_then(Value::as_array);
            let (true, Some(list)) = (super::safety::successful(&body), list) else {
                return Err(fail(
                    "115 could not search this share. No save was submitted.",
                    502,
                ));
            };
            let count = super::safety::count(body.get("data").and_then(|d| d.get("count")))
                .ok_or_else(|| {
                    fail(
                        "Missing or invalid shared folder count. No save was submitted.",
                        502,
                    )
                })?;
            if !jsv::is_safe_integer(count) || count < 0.0 || total.is_some_and(|t| t != count) {
                return Err(fail(
                    "The shared folder changed during lookup. No save was submitted.",
                    502,
                ));
            }
            total = Some(count);
            let len = list.len() as f64;
            if (list.is_empty() && offset < count) || offset + len > count {
                return Err(fail(
                    "115 returned an incomplete share search. No save was submitted.",
                    502,
                ));
            }
            for file in list {
                let key = if jsv::truthy(file.get("fid")) {
                    format!("f:{}", jsv::string(file.get("fid")))
                } else {
                    format!("d:{}", jsv::string(file.get("cid")))
                };
                if !seen.insert(key) {
                    return Err(fail(
                        "115 repeated a search result. No save was submitted.",
                        502,
                    ));
                }
                let fid = jsv::string_if_truthy(file.get("fid"));
                if DIGITS.is_match(&fid)
                    && normalize_name(&jsv::string_or_empty(file.get("n"))) == wanted
                {
                    if let Some(existing) = candidates.iter_mut().find(|c| c.fid == fid) {
                        existing.name = file.get("n").cloned().unwrap_or(Value::Null);
                    } else {
                        candidates.push(Found {
                            fid,
                            name: file.get("n").cloned().unwrap_or(Value::Null),
                        });
                    }
                }
            }
            offset += len;
            if offset == count {
                complete = true;
                break;
            }
        }
        if !complete {
            return Err(fail("Too many shared files match this lookup. Use a link with an exact file ID; no save was submitted.", 422));
        }
        if candidates.len() > 1 {
            return Err(fail("More than one shared file has this exact name. Use a link with an exact file ID; no save was submitted.", 409));
        }
        if let Some(found) = candidates.pop() {
            return Ok(found);
        }
    }
    Err(fail(
        "The exact selected release was not found in this share. No save was submitted.",
        404,
    ))
}
