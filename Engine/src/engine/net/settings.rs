use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROXY_SETTINGS_KEY: &str = "tbot_proxy_settings";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxySettings {
    pub enabled: bool,
    pub auto_detect: bool,
    pub bypass_tun: bool,
    pub direct_interface: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub pass: String,
}

impl Default for ProxySettings {
    fn default() -> Self {
        ProxySettings {
            enabled: true,
            auto_detect: false,
            bypass_tun: false,
            direct_interface: String::new(),
            kind: "http".into(),
            host: "127.0.0.1".into(),
            port: 7897,
            user: String::new(),
            pass: String::new(),
        }
    }
}

#[allow(dead_code)]
impl ProxySettings {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    pub fn is_socks(&self) -> bool {
        self.kind == "socks5"
    }
}

pub fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                let f = n.as_f64().unwrap_or(f64::NAN);
                if f.fract() == 0.0 && f.abs() < 1e21 {
                    format!("{f:.0}")
                } else {
                    f.to_string()
                }
            }
        }
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

pub fn js_parse_int(value: &Value) -> Option<i64> {
    let text = js_string(value);
    let text = text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let end = digits.bytes().take_while(u8::is_ascii_digit).count();
    if end == 0 {
        return None;
    }

    let parsed: i64 = digits[..end.min(18)].parse().ok()?;
    Some(if negative { -parsed } else { parsed })
}

static INTERFACE_ID: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:\d{1,10}|\{?[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}\}?)$",
    )
    .unwrap()
});
static SCHEME: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://").unwrap());
static TRAILING_SLASHES: Lazy<Regex> = Lazy::new(|| Regex::new(r"/+$").unwrap());
static HOST_PORT: Lazy<Regex> = Lazy::new(|| Regex::new(r"^([^:]+):(\d+)$").unwrap());
static BRACKETED: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\[([0-9A-Fa-f:.]+)\](?::(\d+))?$").unwrap());

fn field<'a>(raw: &'a Value, key: &str) -> &'a Value {
    raw.get(key).unwrap_or(&Value::Null)
}

fn text_field(raw: &Value, key: &str) -> String {
    match field(raw, key) {
        Value::Null => String::new(),
        value => js_string(value)
            .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
            .to_string(),
    }
}

pub fn normalize(raw: &Value) -> ProxySettings {
    let mut s = ProxySettings::default();

    if !raw.is_object() {
        return s;
    }
    s.enabled = field(raw, "enabled").as_bool().unwrap_or(true);
    s.auto_detect = field(raw, "autoDetect") == &Value::Bool(true);
    s.bypass_tun = field(raw, "bypassTun") == &Value::Bool(true);
    let interface = field(raw, "directInterface");
    let interface = if js_truthy(interface) {
        js_string(interface)
    } else {
        String::new()
    };
    s.direct_interface = if INTERFACE_ID.is_match(&interface) {
        interface
    } else {
        String::new()
    };
    s.kind = if field(raw, "type") == &Value::String("socks5".into()) {
        "socks5"
    } else {
        "http"
    }
    .into();

    let mut host = text_field(raw, "host");
    host = SCHEME.replace(&host, "").into_owned();
    host = TRAILING_SLASHES.replace(&host, "").into_owned();
    let mut port_value = field(raw, "port").clone();
    if let Some(pasted) = HOST_PORT.captures(&host.clone()) {
        host = pasted[1].to_string();
        port_value = Value::String(pasted[2].to_string());
    } else if let Some(pasted) = BRACKETED.captures(&host.clone()) {
        host = pasted[1].to_string();
        if let Some(port) = pasted.get(2) {
            port_value = Value::String(port.as_str().to_string());
        }
    }
    s.host = if host.is_empty() {
        ProxySettings::default().host
    } else {
        host
    };
    s.port = match js_parse_int(&port_value) {
        Some(port) if (1..=65535).contains(&port) => port as u16,
        _ => ProxySettings::default().port,
    };
    s.user = text_field(raw, "user");
    s.pass = text_field(raw, "pass");
    s
}

#[allow(dead_code)]
pub fn encode_uri_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[allow(dead_code)]
pub fn is_ipv6(host: &str) -> bool {
    host.parse::<std::net::Ipv6Addr>().is_ok()
}

#[allow(dead_code)]
pub fn bracket_host(host: &str) -> String {
    if is_ipv6(host) {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

#[allow(dead_code)]
pub fn proxy_url_for(s: &ProxySettings) -> String {
    let scheme = if s.is_socks() { "socks5h" } else { "http" };
    let auth = if s.user.is_empty() {
        String::new()
    } else {
        format!(
            "{}:{}@",
            encode_uri_component(&s.user),
            encode_uri_component(&s.pass)
        )
    };
    format!("{scheme}://{auth}{}:{}", bracket_host(&s.host), s.port)
}
