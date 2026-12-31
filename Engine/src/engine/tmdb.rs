use super::breaker;
use super::credentials;
use super::jsv;
use super::Shared;
use serde_json::{json, Map, Value};
use std::time::Duration;

pub const API: &str = "https://api.themoviedb.org/3";
use breaker::{Outcome, Scope};

#[derive(Debug, Clone)]
pub enum FetchError {
    Status(u16),
    RateLimited(Duration),
    Unavailable,
    Timeout,
    Transport,
}

impl FetchError {
    fn outcome(&self) -> Outcome {
        match self {
            Self::RateLimited(delay) => Outcome::RateLimited(*delay),
            Self::Status(500..) | Self::Transport => Outcome::Hard,
            Self::Timeout => Outcome::Timeout,
            _ => Outcome::Neutral,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            FetchError::Status(status) => format!("HTTP {status}"),
            Self::RateLimited(_) => "rate limited".into(),
            Self::Unavailable => "temporarily unavailable".into(),
            FetchError::Timeout => "no answer in time".into(),
            FetchError::Transport => "no response (connection failed)".into(),
        }
    }
}

fn rate_delay(value: Option<&str>) -> Duration {
    value
        .and_then(|v| {
            v.trim()
                .parse::<u64>()
                .ok()
                .map(Duration::from_secs)
                .or_else(|| {
                    httpdate::parse_http_date(v)
                        .ok()?
                        .duration_since(std::time::SystemTime::now())
                        .ok()
                })
        })
        .filter(|d| !d.is_zero())
        .unwrap_or(Duration::from_secs(30))
}

pub fn query_pairs(params: &Map<String, Value>) -> Vec<(String, String)> {
    params
        .iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| (k.clone(), jsv::string(Some(v))))
        .collect()
}

async fn fetch_url(
    engine: &Shared,
    url: &str,
    params: &Map<String, Value>,
    token: &str,
    timeout: Duration,
) -> Result<Value, FetchError> {
    let mut parsed = url::Url::parse(url).map_err(|_| FetchError::Transport)?;
    let pairs = query_pairs(params);
    if !pairs.is_empty() {
        parsed.query_pairs_mut().extend_pairs(pairs);
    }
    let client = engine
        .net
        .client(&parsed, None)
        .await
        .map_err(|_| FetchError::Transport)?;
    let request = client
        .get(parsed)
        .bearer_auth(token)
        .timeout(timeout)
        .build()
        .map_err(|_| FetchError::Transport)?;
    let response =
        crate::engine::search::http::execute_with_handshake_retry(&client, request, timeout)
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    FetchError::Timeout
                } else {
                    FetchError::Transport
                }
            })?;
    let status = response.status();
    if status.as_u16() == 429 {
        return Err(FetchError::RateLimited(rate_delay(
            response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()),
        )));
    }
    if !status.is_success() {
        return Err(FetchError::Status(status.as_u16()));
    }
    let bytes = read_capped(response, MAX_BODY).await?;
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or(FetchError::Transport)
}

pub const MAX_BODY: usize = 8 * 1024 * 1024;

pub async fn read_capped(
    mut response: reqwest::Response,
    cap: usize,
) -> Result<Vec<u8>, FetchError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| {
        if e.is_timeout() {
            FetchError::Timeout
        } else {
            FetchError::Transport
        }
    })? {
        if body.len() + chunk.len() > cap {
            return Err(FetchError::Transport);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub async fn fetch(
    engine: &Shared,
    scope: Scope,
    endpoint: &str,
    params: &Map<String, Value>,
    token: &str,
    timeout: Duration,
) -> Result<Value, FetchError> {
    let permit = breaker::begin(engine, scope).ok_or(FetchError::Unavailable)?;
    if token.is_empty() || credentials::tmdb_read_token(engine) != token {
        return Err(FetchError::Unavailable);
    }
    let result = fetch_url(engine, &api_url(engine, endpoint), params, token, timeout).await;
    if credentials::tmdb_read_token(engine) != token {
        return Err(FetchError::Unavailable);
    }
    if !permit.finish(
        result
            .as_ref()
            .err()
            .map_or(Outcome::Success, FetchError::outcome),
    ) {
        return Err(FetchError::Unavailable);
    }
    result
}

pub fn api_url(engine: &Shared, endpoint: &str) -> String {
    #[cfg(test)]
    if let Some(root) = engine
        .config
        .raw("TBOT_TEST_TMDB_URL")
        .filter(|root| root.starts_with("http://127.0.0.1:"))
    {
        return format!("{root}{endpoint}");
    }
    let _ = engine;
    format!("{API}{endpoint}")
}

pub fn with_language(params: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("language".into(), json!("en-US"));
    for (k, v) in params {
        out.insert(k.clone(), v.clone());
    }
    out
}

pub async fn tmdb_get(
    engine: &Shared,
    endpoint: &str,
    params: &Map<String, Value>,
    timeout: Duration,
) -> Option<Value> {
    let token = credentials::tmdb_read_token(engine);
    if token.is_empty() {
        return None;
    }
    match fetch(
        engine,
        Scope::Identity,
        endpoint,
        &with_language(params),
        &token,
        timeout,
    )
    .await
    {
        Ok(value) => Some(value),
        Err(error) => {
            crate::log::log(format!("[TMDb] {endpoint} failed: {}", error.describe()));
            None
        }
    }
}

fn verified_season_count(detail: &Value) -> Option<i64> {
    let count = detail["number_of_seasons"].as_i64().filter(|n| *n > 0)?;
    let seasons = detail["seasons"].as_array()?;
    let numbers: std::collections::HashSet<_> = seasons
        .iter()
        .filter_map(|s| s["season_number"].as_i64().filter(|n| *n > 0))
        .collect();
    (numbers.len() as i64 == count && numbers.iter().all(|n| *n <= count)).then_some(count)
}

/// Count regular seasons only after checking the exact selected series.
pub(crate) fn identity_season_count(selected: &Value, detail: &Value) -> Option<i64> {
    let id = selected["id"].as_i64().filter(|id| *id > 0)?;
    if detail["id"] != id {
        return None;
    }
    verified_season_count(detail)
}

pub struct Query(Vec<(String, String)>);

impl Query {
    pub fn parse(raw: Option<&str>) -> Self {
        Query(
            url::form_urlencoded::parse(raw.unwrap_or("").as_bytes())
                .into_owned()
                .collect(),
        )
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let values: Vec<&str> = self
            .0
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .collect();
        if values.is_empty() {
            None
        } else {
            Some(values.join(","))
        }
    }

    pub fn single(&self, name: &str) -> Option<String> {
        let mut values = self.0.iter().filter(|(k, _)| k == name);
        let first = values.next()?;
        if values.next().is_some() {
            return None;
        }
        Some(first.1.clone())
    }

    pub fn object(&self) -> Map<String, Value> {
        let mut out = Map::new();
        for (key, _) in &self.0 {
            if !out.contains_key(key) {
                out.insert(
                    key.clone(),
                    Value::String(self.get(key).unwrap_or_default()),
                );
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verified_counts_require_the_selected_id_and_contiguous_seasons() {
        let selected = json!({"id":13});
        let mut details = json!({"id":13,"number_of_seasons":2,"seasons":[{"season_number":0},{"season_number":1},{"season_number":2}]});
        assert_eq!(identity_season_count(&selected, &details), Some(2));
        assert_eq!(identity_season_count(&json!({"id":30}), &details), None);
        details["seasons"][2]["season_number"] = json!(3);
        assert_eq!(identity_season_count(&selected, &details), None);
    }
}
