use serde::Serialize;
use serde_json::Value;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Candidate {
    pub host: String,
    pub port: u16,
    #[serde(rename = "type")]
    pub kind: String,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Detection {
    pub ok: bool,
    pub found: Option<(String, u16, String)>,
    pub source: Option<String>,
    pub message: String,
}

impl Detection {
    pub fn failed(message: &str) -> Self {
        Detection {
            ok: false,
            found: None,
            source: None,
            message: message.into(),
        }
    }
}

static PROXY_OWNER: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
    regex::Regex::new(
        r"(?i)^(mihomo|clash|clash-meta|clash-verge|verge-mihomo|sing-box|singbox|v2rocket)(-.*)?$",
    )
    .unwrap()
});

#[cfg(any())]
fn listener_priority(&(ip, port): &(std::net::IpAddr, u16)) -> u8 {
    let local = ip.is_loopback() || ip.is_unspecified();
    if !local {
        return 3;
    }
    if matches!(
        port,
        7897 | 7890 | 10808 | 10809 | 7891 | 7892 | 7893 | 1080
    ) {
        0
    } else if matches!(port, 9090 | 9097 | 19090 | 19091 | 19092) {
        2
    } else {
        1
    }
}

#[cfg(any())]
fn sort_listeners(listeners: &mut [(std::net::IpAddr, u16)]) {
    listeners.sort_by_key(listener_priority);
}

#[cfg(any())]
fn strip_exe_suffix(file: &str) -> &str {
    let split = file.len().saturating_sub(4);
    if file.len() > 4 && file.is_char_boundary(split) && file[split..].eq_ignore_ascii_case(".exe")
    {
        &file[..split]
    } else {
        file
    }
}

#[cfg(any())]
fn is_proxy_owner_exe(file: &str) -> bool {
    PROXY_OWNER.is_match(strip_exe_suffix(file))
}

pub async fn read_windows_endpoints() -> Result<Value, String> {
    Ok(serde_json::json!({}))
}

fn parse_endpoint(value: &str, default_kind: &str) -> Option<(String, u16, String)> {
    let has_scheme = regex::Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://")
        .ok()?
        .is_match(value);
    let text = if has_scheme {
        value.to_string()
    } else {
        format!("{default_kind}://{value}")
    };
    let url = url::Url::parse(&text).ok()?;
    let scheme = url.scheme();
    if !["http", "socks", "socks5", "socks5h"].contains(&scheme)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !(url.path().is_empty() || url.path() == "/")
    {
        return None;
    }
    let port = url
        .port()
        .unwrap_or(if scheme == "http" { 80 } else { 1080 });
    let host = url
        .host_str()?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    if host.is_empty() || port == 0 {
        return None;
    }
    Some((
        host,
        port,
        if scheme.starts_with("socks") {
            "socks5"
        } else {
            "http"
        }
        .into(),
    ))
}

pub fn candidates_from(metadata: &Value) -> Vec<Candidate> {
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut add = |found: Option<(String, u16, String)>, source: &str| {
        if let Some((host, port, kind)) = found {
            if !candidates
                .iter()
                .any(|c| c.host == host && c.port == port && c.kind == kind)
            {
                candidates.push(Candidate {
                    host,
                    port,
                    kind,
                    source: source.into(),
                });
            }
        }
    };
    let pair = regex::Regex::new(r"(?i)^(?:(http|https|socks|socks5)=)?(.+)$").unwrap();
    let enabled = metadata
        .get("enabled")
        .map(|v| v.as_bool().unwrap_or(false) || v.as_i64().unwrap_or(0) != 0)
        .unwrap_or(false);
    if enabled {
        if let Some(server) = metadata.get("server").and_then(Value::as_str) {
            for entry in server.split(';').take(8) {
                if let Some(m) = pair.captures(entry.trim()) {
                    let socks = m
                        .get(1)
                        .map(|s| s.as_str().to_ascii_lowercase().starts_with("socks"))
                        .unwrap_or(false);
                    add(
                        parse_endpoint(m[2].trim(), if socks { "socks5" } else { "http" }),
                        "Windows proxy",
                    );
                }
            }
        }
    }

    let listeners = metadata
        .get("listeners")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for listener in listeners.iter().take(12) {
        let address = listener
            .get("LocalAddress")
            .and_then(Value::as_str)
            .unwrap_or("");
        let host = match address {
            "0.0.0.0" => "127.0.0.1",
            "::" => "::1",
            other => other,
        };
        if host.parse::<std::net::IpAddr>().is_err() {
            continue;
        }
        let Some(port) = listener
            .get("LocalPort")
            .and_then(Value::as_u64)
            .filter(|p| (1..=65535).contains(p))
        else {
            continue;
        };
        add(
            Some((host.into(), port as u16, "http".into())),
            "Proxy app listener",
        );
        add(
            Some((host.into(), port as u16, "socks5".into())),
            "Proxy app listener",
        );
    }
    candidates.truncate(16);
    candidates
}

pub async fn detect_proxy() -> Detection {
    detect_with(read_windows_endpoints(), |c: Candidate| async move {
        super::tunnel::probe_proxy(
            &c.host,
            c.port,
            c.kind == "socks5",
            Duration::from_millis(1400),
        )
        .await
    })
    .await
}

pub async fn detect_with<R, P, F>(read: R, probe: P) -> Detection
where
    R: std::future::Future<Output = Result<Value, String>>,
    P: Fn(Candidate) -> F,
    F: std::future::Future<Output = bool>,
{
    detect_within(read, probe, Duration::from_secs(10)).await
}

async fn detect_within<R, P, F>(read: R, probe: P, limit: Duration) -> Detection
where
    R: std::future::Future<Output = Result<Value, String>>,
    P: Fn(Candidate) -> F,
    F: std::future::Future<Output = bool>,
{
    let work = async {
        let metadata = match read.await {
            Ok(metadata) => metadata,
            Err(_) => {
                return Detection::failed(
                    "Could not read proxy endpoints. Enter the address and port manually.",
                )
            }
        };
        let candidates = candidates_from(&metadata);
        for batch in candidates.chunks(2) {
            let results = futures::future::join_all(batch.iter().cloned().map(&probe)).await;
            if let Some((found, _)) = batch.iter().zip(results).find(|(_, ok)| *ok) {
                return Detection {
                    ok: true,
                    found: Some((found.host.clone(), found.port, found.kind.clone())),
                    source: Some(found.source.clone()),
                    message: "Proxy endpoint detected and protocol checked.".into(),
                };
            }
        }
        Detection::failed("No working proxy was detected. Start your proxy app or enter its address and port manually.")
    };
    tokio::time::timeout(limit, work)
        .await
        .unwrap_or_else(|_| Detection::failed("No working proxy was detected. Start your proxy app or enter its address and port manually."))
}
