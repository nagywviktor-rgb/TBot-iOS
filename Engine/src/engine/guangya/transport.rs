use super::{Fail, API_ORIGIN};
use reqwest::{Client, Url};
use serde_json::Value;
use std::time::Duration;
use tokio::time::{sleep, Instant};

pub(super) fn safe_read(url: &str) -> bool {
    matches!(
        url.strip_prefix(API_ORIGIN),
        Some(
            "/assets/v1/get_assets"
                | "/userres/v1/file/get_file_list"
                | "/userres/v1/file/get_file_detail"
                | "/userres/v1/get_task_status"
                | "/cloudcollection/v1/list_task"
        )
    )
}

pub(super) fn transient_status(status: u16) -> bool {
    matches!(status, 408 | 500 | 502 | 503 | 504)
}

fn interrupted(e: reqwest::Error) -> Fail {
    if e.is_timeout() {
        Fail::temporary(504, "Guangyapan did not answer in time. Try again shortly.")
    } else if !e.is_builder()
        && !e.is_redirect()
        && (e.is_connect() || e.is_request() || e.is_body() || e.is_decode())
    {
        Fail::temporary(
            502,
            "The connection to Guangyapan was interrupted. Try again shortly.",
        )
    } else {
        Fail::new(502, "Could not send the request to Guangyapan.")
    }
}

async fn attempt(
    client: &Client,
    url: &Url,
    headers: &[(&str, String)],
    body: &str,
    timeout: Duration,
) -> Result<(u16, Value, bool), Fail> {
    let mut request = client
        .post(url.clone())
        .timeout(timeout)
        .header("content-type", "application/json")
        .header("accept", "application/json");
    for (k, v) in headers {
        request = request.header(*k, v);
    }
    let mut response = request
        .body(body.to_owned())
        .send()
        .await
        .map_err(interrupted)?;
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .contains_key(reqwest::header::RETRY_AFTER);
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| {
        let mut fail = interrupted(e);
        if retry_after || (status >= 400 && !transient_status(status)) {
            fail.temporary = false;
        }
        fail
    })? {
        if bytes.len() + chunk.len() > 8 * 1024 * 1024 {
            return Err(Fail::new(502, "Guangyapan answer was too large."));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        retry_after,
    ))
}

pub(super) async fn post_json(
    client: &Client,
    url: Url,
    headers: &[(&str, String)],
    body: &Value,
    budget: Duration,
    retry_read: bool,
    check_session: impl Fn() -> Result<(), Fail>,
) -> Result<(u16, Value), Fail> {
    let deadline = Instant::now() + budget;
    let body = body.to_string();
    let mut retries = 0;
    loop {
        check_session()?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Fail::temporary(
                504,
                "Guangyapan did not answer in time. Try again shortly.",
            ));
        }
        let timeout = if retry_read && retries == 0 {
            remaining
                .min(Duration::from_secs(9))
                .min(budget.mul_f32(0.6))
        } else {
            remaining
        };
        let result = match attempt(client, &url, headers, &body, timeout).await {
            Ok((status, value, hold)) => {
                if retry_read && (200..300).contains(&status) && !value.is_object() {
                    let error = Fail::temporary(
                        502,
                        "Guangyapan returned an incomplete response. Try again shortly.",
                    );
                    if hold {
                        return Err(error);
                    }
                    Err(error)
                } else if hold || !transient_status(status) {
                    return Ok((status, value));
                } else {
                    Ok((status, value))
                }
            }
            Err(e) if e.temporary => Err(e),
            Err(e) => return Err(e),
        };
        if !retry_read || retries == 2 {
            return result;
        }
        let pause = Duration::from_millis(
            (if retries == 0 { 220 } else { 650 }) + rand::random_range(0..100),
        );
        if deadline.saturating_duration_since(Instant::now()) < pause + Duration::from_millis(650) {
            return result;
        }
        sleep(pause).await;
        retries += 1;
    }
}
