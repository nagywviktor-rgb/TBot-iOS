use super::settings::ProxySettings;
use once_cell::sync::Lazy;
use regex::Regex;

pub const FILMPARSER_SOURCE: &str = "不太灵（filmparser.xyz)";

pub const SOURCE_ROUTES: &[(&str, Route)] = &[
    ("AList", Route::Direct),
    ("Knaben", Route::Direct),
    ("Mini4k", Route::Direct),
    ("BitSearch API", Route::Direct),
    ("BT4G", Route::Direct),
    ("LimeTorrents", Route::Direct),
    (FILMPARSER_SOURCE, Route::Direct),
    ("SeedHub", Route::Direct),
    ("Torrent Claw (VIP)", Route::Direct),
    ("WatchSoMuch", Route::Direct),
    ("Torrentela", Route::Direct),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Route {
    Direct,
    Proxy,
    Plain,
    Lan,
}

pub fn source_route(name: &str) -> Option<Route> {
    SOURCE_ROUTES
        .iter()
        .find(|(source, _)| *source == name)
        .map(|(_, route)| *route)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transport {
    Plain,
    Bound(String),
    Relay,
    Proxy,
}

static DIRECT_DOMAIN: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(^|\.)(115\.com|qq\.com|guangyapan\.com)$").unwrap());

static PREFER_DIRECT_DOMAIN: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(^|\.)(knaben\.org)$").unwrap());
static DOTTED_QUAD: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(\d+)\.(\d+)\.(\d+)\.\d+$").unwrap());

pub fn is_bypass_host(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() {
        return false;
    }
    if h == "localhost" || h.ends_with(".localhost") || h == "::1" || h == "[::1]" {
        return true;
    }
    if DIRECT_DOMAIN.is_match(&h) {
        return true;
    }
    let Some(m) = DOTTED_QUAD.captures(&h) else {
        return false;
    };
    let a: u64 = m[1].parse().unwrap_or(u64::MAX);
    let b: u64 = m[2].parse().unwrap_or(u64::MAX);
    a == 127
        || a == 10
        || a == 0
        || (a == 192 && b == 168)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 169 && b == 254)
        || (a == 198 && (b == 18 || b == 19))
}

pub fn is_prefer_direct_host(host: &str) -> bool {
    !host.is_empty() && PREFER_DIRECT_DOMAIN.is_match(&host.to_lowercase())
}

static BITSEARCH: Lazy<Regex> = Lazy::new(|| Regex::new(r"(^|\.)bitsearch\.(eu|to)$").unwrap());
static API_PATH: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^/api(?:/|$)").unwrap());
pub const SOURCE_HOSTS: &[(&str, &str)] = &[
    ("Knaben", "knaben.org"),
    ("BT4G", "bt4gprx.com"),
    ("Mini4k", "mini4k.io"),
    ("Mini4k", "mini4k.com"),
    ("LimeTorrents", "limetorrents.fun"),
    (FILMPARSER_SOURCE, "filmparser.xyz"),
    ("SeedHub", "seedhub.cc"),
    ("Torrent Claw (VIP)", "torrentclaw.com"),
    ("WatchSoMuch", "watchsomuch.to"),
    ("Torrentela", "torrentela.com"),
];

pub fn direct_browser_hosts() -> impl Iterator<Item = &'static str> {
    SOURCE_HOSTS
        .iter()
        .filter(|(source, _)| source_route(source) == Some(Route::Direct))
        .map(|(_, domain)| *domain)
}

pub fn source_for_request(url: &url::Url, source: Option<&str>) -> Option<&'static str> {
    if let Some(name) = source {
        if let Some((known, _)) = SOURCE_ROUTES.iter().find(|(known, _)| *known == name) {
            return Some(known);
        }
    }
    let host = url.host_str().unwrap_or("").to_lowercase();
    if BITSEARCH.is_match(&host) && API_PATH.is_match(url.path()) {
        return Some("BitSearch API");
    }
    SOURCE_HOSTS
        .iter()
        .find(|(_, domain)| {
            host.strip_suffix(*domain)
                .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('.'))
        })
        .map(|(name, _)| *name)
}

pub fn fixed_source_route(url: &url::Url, source: Option<&str>, lab: bool) -> Option<Route> {
    if lab {
        return None;
    }
    source_for_request(url, source).and_then(source_route)
}

pub fn is_loopback_host(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => v4.is_loopback(),
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
            }
        };
    }
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    name == "localhost" || name.ends_with(".localhost")
}

pub fn choose(
    url: &url::Url,
    source: Option<&str>,
    explicit: Option<Route>,
    settings: &ProxySettings,
    lab: bool,
    lan: impl FnOnce() -> Option<String>,
) -> Transport {
    let host = url.host_str().unwrap_or("").to_string();
    let loopback = is_loopback_host(&host);
    let direct_route = || {
        if settings.bypass_tun {
            Transport::Relay
        } else {
            Transport::Plain
        }
    };
    match explicit.or_else(|| fixed_source_route(url, source, lab)) {
        Some(Route::Direct) => {
            return if loopback {
                Transport::Plain
            } else {
                direct_route()
            }
        }
        Some(Route::Proxy) if settings.enabled => return Transport::Proxy,
        Some(Route::Proxy) => return Transport::Plain,
        Some(Route::Plain) => return Transport::Plain,
        Some(Route::Lan) => {
            if settings.bypass_tun && !loopback {
                return Transport::Relay;
            }
            return match lan() {
                Some(address) => Transport::Bound(address),
                None => Transport::Plain,
            };
        }
        None => {}
    }
    let bypass = is_bypass_host(&host) || is_prefer_direct_host(&host);
    if settings.bypass_tun && !loopback && bypass {
        return Transport::Relay;
    }
    if !settings.enabled || bypass {
        return Transport::Plain;
    }
    Transport::Proxy
}

pub fn browser_goes_direct(url: &url::Url, lab: bool) -> bool {
    let host = url.host_str().unwrap_or("");
    match fixed_source_route(url, None, lab) {
        Some(Route::Direct) => true,
        Some(Route::Proxy) => false,
        _ => is_bypass_host(host) || is_prefer_direct_host(host),
    }
}

#[test]
fn phone_sources_do_not_require_a_desktop_proxy() {
    let settings = ProxySettings {
        enabled: false,
        bypass_tun: false,
        ..Default::default()
    };
    for &(name, host) in SOURCE_HOSTS {
        let url = url::Url::parse(&format!("https://{host}/")).unwrap();
        for route in [None, Some(Route::Proxy)] {
            assert_eq!(
                choose(&url, Some(name), route, &settings, false, || None),
                Transport::Plain
            );
        }
    }
}
