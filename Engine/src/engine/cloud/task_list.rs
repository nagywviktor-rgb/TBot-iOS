use super::safety::{fail, successful};
use super::{jsv, CloudError};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::future::Future;

static TASK_ID: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(?:[a-f0-9]{32}|[a-f0-9]{40})$").unwrap());

fn explicit_zero(value: Option<&Value>) -> bool {
    value.is_some_and(|v| v.as_f64() == Some(0.0) || v.as_str() == Some("0"))
}

pub async fn fetch_all_tasks<F, Fut>(
    mut fetch_page: F,
    max_pages: u32,
) -> Result<Vec<Value>, CloudError>
where
    F: FnMut(u32) -> Fut,
    Fut: Future<Output = Result<Value, CloudError>>,
{
    let mut tasks = Vec::new();
    let mut hashes = HashSet::new();
    let mut expected: Option<f64> = None;
    let mut expected_tasks: Option<f64> = None;
    for page in 1..=max_pages {
        let body = fetch_page(page).await?;
        if !successful(&body) {
            return Err(fail("115 did not confirm the task listing.", 502));
        }

        let raw_pages = match body.get("page_count") {
            Some(v) if !v.is_null() => Some(v),
            _ => body.get("data").and_then(|d| d.get("page_count")),
        };
        let listing = if body.get("tasks").is_some_and(|v| !v.is_null()) {
            &body
        } else if body.get("data").is_some_and(|d| d.get("tasks").is_some()) {
            &body["data"]
        } else {
            &body
        };
        if let Some(raw_count) = listing.get("count") {
            let count = super::safety::count(Some(raw_count))
                .ok_or_else(|| fail("Invalid 115 task count.", 502))?;
            if expected_tasks.is_some_and(|prior| prior != count) {
                return Err(fail("115 task count changed while loading.", 502));
            }
            expected_tasks = Some(count);
        }

        let rows = match listing.get("tasks") {
            Some(Value::Array(rows)) => rows.as_slice(),
            Some(Value::Null)
                if page == 1 && explicit_zero(listing.get("count")) && explicit_zero(raw_pages) =>
            {
                &[]
            }
            _ => return Err(fail("Invalid 115 task listing.", 502)),
        };
        if let Some(raw) = raw_pages {
            let count = super::safety::count(Some(raw))
                .ok_or_else(|| fail("115 task pagination could not be verified.", 502))?;
            if !jsv::is_safe_integer(count)
                || count < 0.0
                || count > max_pages as f64
                || (count == 0.0 && !rows.is_empty())
            {
                return Err(fail("115 task pagination could not be verified.", 502));
            }
            if expected.is_some_and(|e| e != count) {
                return Err(fail(
                    "115 task list changed while loading. Retry the request.",
                    502,
                ));
            }
            expected = Some(count);
        }
        for row in rows {
            let id = jsv::first_truthy(&[row.get("info_hash"), row.get("hash")]);
            let hash = jsv::string_or_empty(id).to_lowercase();
            if !TASK_ID.is_match(&hash) {
                return Err(fail(
                    "115 returned an unreadable task ID. Refresh Cloud and retry.",
                    502,
                ));
            }
            if !hashes.insert(hash) {
                return Err(fail(
                    "115 task pages overlap. Refresh Cloud and retry.",
                    502,
                ));
            }
            tasks.push(row.clone());
        }
        if expected_tasks.is_some_and(|count| (tasks.len() as f64) > count) {
            return Err(fail("115 task count contradicts its listing.", 502));
        }
        if let Some(e) = expected {
            if page as f64 >= e {
                if expected_tasks.is_some_and(|count| count != tasks.len() as f64) {
                    return Err(fail("115 task listing is incomplete.", 502));
                }
                return Ok(tasks);
            }
        }
        if rows.is_empty() {
            if expected.is_some_and(|e| (page as f64) < e) {
                return Err(fail(
                    "115 task listing ended before all pages were loaded.",
                    502,
                ));
            }
            if expected_tasks.is_some_and(|count| count != tasks.len() as f64) {
                return Err(fail("115 task listing is incomplete.", 502));
            }
            return Ok(tasks);
        }
    }
    Err(fail(
        "115 task listing is incomplete. No task absence can be confirmed.",
        502,
    ))
}
