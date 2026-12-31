//! Explicit verification in Settings is the only mobile provider operation.
use super::Shared;
use serde_json::{json, Map, Value};
use std::time::Duration;

const API: &str = "https://api.opensubtitles.com/api/v1";
const AGENT: &str = "TBot v1.0.1";
const REJECTED: &str =
    "OpenSubtitles rejected the API key or account. Check Settings > Connections.";
const INVALID_HOST: &str = "Invalid OpenSubtitles API host.";

fn provider_base(host: &str) -> Result<String, String> {
    let raw = if host.starts_with("https://") {
        host.to_owned()
    } else {
        format!("https://{host}")
    };
    let url = url::Url::parse(&raw).map_err(|_| INVALID_HOST)?;
    let domain = url.host_str().ok_or(INVALID_HOST)?;
    if url.scheme() != "https"
        || !(domain == "opensubtitles.com" || domain.ends_with(".opensubtitles.com"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return Err(INVALID_HOST.into());
    }
    Ok(format!("https://{domain}/api/v1"))
}

async fn verify_request(
    engine: &Shared,
    endpoint: &str,
    key: &str,
    token: Option<&str>,
    login: Option<Value>,
) -> Result<Value, String> {
    let mut url = url::Url::parse(endpoint).map_err(|_| INVALID_HOST)?;
    let origin = url.origin();
    let path = url.path().to_owned();
    for _ in 0..4 {
        let client = engine.net.client_no_redirects(&url, None).await?;
        let mut request = if let Some(data) = &login {
            client.post(url.clone()).json(data)
        } else {
            client.get(url.clone())
        };
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let request = request
            .header("Api-Key", key)
            .header("User-Agent", AGENT)
            .timeout(Duration::from_secs(25))
            .build()
            .map_err(|_| "Invalid OpenSubtitles request.")?;
        let response = if login.is_some() {
            client.execute(request).await
        } else {
            crate::engine::search::http::execute_with_handshake_retry(
                &client,
                request,
                Duration::from_secs(25),
            )
            .await
        }
        .map_err(|_| "OpenSubtitles could not be reached.")?;
        match response.status().as_u16() {
            200..=299 => {
                let bytes = crate::engine::tmdb::read_capped(response, 8 * 1024 * 1024)
                    .await
                    .map_err(|_| "OpenSubtitles response was interrupted or too large.")?;
                return serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .filter(Value::is_object)
                    .ok_or_else(|| "OpenSubtitles returned an unreadable response.".into());
            }
            300..=399 if login.is_none() => {
                url = response
                    .headers()
                    .get("location")
                    .and_then(|h| h.to_str().ok())
                    .and_then(|loc| url.join(loc).ok())
                    .filter(|next| {
                        next.origin() == origin
                            && next.path() == path
                            && next.username().is_empty()
                            && next.password().is_none()
                    })
                    .ok_or(INVALID_HOST)?;
            }
            401 | 403 => return Err(REJECTED.into()),
            402 | 406 | 429 => {
                return Err("OpenSubtitles has reached a service limit. Try again later.".into())
            }
            _ => return Err("OpenSubtitles returned an error.".into()),
        }
    }
    Err("Too many OpenSubtitles redirects.".into())
}

pub(crate) async fn validate_account(
    engine: &Shared,
    values: &Map<String, Value>,
) -> Result<(), String> {
    let get = |key: &str| values.get(key).and_then(Value::as_str).unwrap_or("");
    let key = get("apiKey");
    if key.is_empty() {
        return Err("Add an OpenSubtitles API key in Settings > Connections.".into());
    }
    let mut base = API.to_owned();
    let mut token = None;
    if !get("username").is_empty() {
        let login = json!({"username":get("username"),"password":get("password")});
        let reply = verify_request(engine, &format!("{API}/login"), key, None, Some(login)).await?;
        token = Some(
            reply["token"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(REJECTED)?
                .to_owned(),
        );
        if let Some(host) = reply["base_url"].as_str() {
            base = provider_base(host)?;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    verify_request(
        engine,
        &format!("{base}/infos/languages"),
        key,
        token.as_deref(),
        None,
    )
    .await
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_opensubtitles_hosts_can_receive_the_account_check() {
        assert_eq!(provider_base("api.opensubtitles.com").unwrap(), API);
        for host in [
            "https://other.invalid",
            "https://api.opensubtitles.com.invalid",
            "user@api.opensubtitles.com",
            "api.opensubtitles.com:9000",
            "http://api.opensubtitles.com",
        ] {
            assert!(provider_base(host).is_err(), "{host}");
        }
    }
}
