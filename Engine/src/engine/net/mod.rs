pub mod adapters;
pub mod detect;
mod dns_guard;
mod manager;
pub mod relay;
mod relay_idle;
pub mod router;
pub mod routes;
pub mod routing;
mod server;
pub mod settings;
pub mod tunnel;

pub use routing::{Route, Transport};
pub use settings::{ProxySettings, PROXY_SETTINGS_KEY};
pub use tunnel::Endpoint;

use crate::log::log;
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, watch};

const LAN_ADDRESS_TTL: Duration = Duration::from_secs(10);
type LanAddress = (Option<String>, Option<String>, std::time::Instant);

pub const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

pub const SETUP_FAILED: &str = "Network setup failed. Restart TBot to retry.";
const DIRECT_UNAVAILABLE: &str =
    "Direct connection unavailable. Check Settings → Connections → Proxy.";

#[derive(Clone, Debug, PartialEq)]
enum Startup {
    Pending,
    Ready,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ClientKey {
    Plain,
    PublicPlain,
    Bound(String),
    PublicBound(String),
    Relay(u16, u64),
    PublicRelay(u16, u64),
    Proxy(String),
}

fn guarded_redirects() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("Too many redirects");
        }
        let started_local = attempt.previous().first().is_some_and(local_target);
        if local_target(attempt.url()) && !started_local {
            return attempt.error("Redirect to a local address refused");
        }
        attempt.follow()
    })
}

fn local_target(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => dns_guard::is_private(std::net::IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => dns_guard::is_private(std::net::IpAddr::V6(ip)),
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        None => true,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RedirectMode {
    Follow,
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Protocols {
    Http1,
    Tmdb,
    Negotiated,
    NegotiatedBackup,
}

#[derive(Clone, Debug, Default)]
struct State {
    settings: ProxySettings,
    relay: Option<(u16, u64)>,
    router_port: u16,
}

fn common_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(15))
        .pool_idle_timeout(Duration::from_secs(60))
        .gzip(true)
        .brotli(true)
        .deflate(true)
}

pub fn base_builder() -> reqwest::ClientBuilder {
    common_builder().http1_only()
}

fn source_builder() -> reqwest::ClientBuilder {
    common_builder()
        .pool_idle_timeout(Duration::from_secs(300))
        .http2_keep_alive_interval(Duration::from_secs(10))
        .http2_keep_alive_timeout(Duration::from_secs(5))
        .http2_keep_alive_while_idle(true)
}

pub(crate) struct Inner {
    startup: watch::Sender<Startup>,
    state: RwLock<State>,
    clients: Mutex<HashMap<(ClientKey, RedirectMode, Protocols), reqwest::Client>>,
    lab: bool,
    server: bool,
    browser_guard: Mutex<Option<router::RouterHandle>>,
    persist_settings: bool,
    startup_override: Option<ProxySettings>,
    keep_saved_row: AtomicBool,
    alist_bind_ip: RwLock<Option<String>>,
    lan_address: Mutex<Option<LanAddress>>,
    manager: manager::Manager,
    changes: broadcast::Sender<()>,
    warned_chrome_auth: AtomicBool,
    closed: AtomicBool,
    shutdown: watch::Sender<bool>,
}

pub struct Net {
    inner: Arc<Inner>,
}

impl Net {
    pub fn new() -> Self {
        Self::with_execution(
            Box::new(manager::RealHooks),
            false,
            false,
            Some(ProxySettings {
                enabled: false,
                auto_detect: false,
                bypass_tun: false,
                ..Default::default()
            }),
        )
    }

    pub(crate) fn with_hooks(hooks: Box<dyn manager::Hooks>, lab: bool) -> Self {
        Self::with_execution(hooks, lab, true, None)
    }

    fn with_execution(
        hooks: Box<dyn manager::Hooks>,
        lab: bool,
        persist_settings: bool,
        startup_override: Option<ProxySettings>,
    ) -> Self {
        let (startup, _) = watch::channel(Startup::Pending);
        let (changes, _) = broadcast::channel(8);
        let (shutdown, _) = watch::channel(false);
        Net {
            inner: Arc::new(Inner {
                startup,
                state: RwLock::new(State::default()),
                clients: Mutex::new(HashMap::new()),
                lab,
                server: false,
                browser_guard: Mutex::new(None),
                persist_settings,
                startup_override,
                keep_saved_row: AtomicBool::new(false),
                alist_bind_ip: RwLock::new(None),
                lan_address: Mutex::new(None),
                manager: manager::Manager::new(hooks),
                changes,
                warned_chrome_auth: AtomicBool::new(false),
                closed: AtomicBool::new(false),
                shutdown,
            }),
        }
    }

    pub fn set_alist_bind_ip(&self, value: Option<String>) {
        *self.inner.alist_bind_ip.write() = value.filter(|v| !v.trim().is_empty());
    }

    pub fn start(&self, db: Arc<super::db::Db>) {
        self.inner.manager.attach_db(db.clone());
        let inner = self.inner.clone();
        let started = std::time::Instant::now();
        crate::engine::runtime::spawn(async move {
            let result = startup(&inner, &db).await;
            match &result {
                Ok(()) => log(format!(
                    "[Startup] network ready after {}ms",
                    started.elapsed().as_millis()
                )),
                Err(message) => log(format!(
                    "[proxy] connection initialization failed: {message}"
                )),
            }
            let _ = inner.startup.send_replace(match result {
                Ok(()) => Startup::Ready,
                Err(message) => Startup::Failed(message),
            });
        });
    }

    pub async fn ready(&self) -> Result<(), String> {
        self.inner.ready().await
    }

    pub async fn client(
        &self,
        url: &url::Url,
        source: Option<&str>,
    ) -> Result<reqwest::Client, String> {
        self.ready().await?;
        self.inner
            .client_for(url, source, None, RedirectMode::Follow, Protocols::Http1)
    }

    pub async fn source_client(
        &self,
        url: &url::Url,
        source: &str,
        route: Option<Route>,
        backup: bool,
    ) -> Result<reqwest::Client, String> {
        self.ready().await?;
        self.inner.client_for(
            url,
            route.is_none().then_some(source),
            route,
            RedirectMode::Follow,
            source_protocols(backup),
        )
    }

    pub async fn source_client_no_redirects(
        &self,
        url: &url::Url,
        source: &str,
        route: Option<Route>,
        backup: bool,
    ) -> Result<reqwest::Client, String> {
        self.ready().await?;
        self.inner.client_for(
            url,
            route.is_none().then_some(source),
            route,
            RedirectMode::Disabled,
            source_protocols(backup),
        )
    }

    pub async fn client_no_redirects(
        &self,
        url: &url::Url,
        source: Option<&str>,
    ) -> Result<reqwest::Client, String> {
        self.ready().await?;
        self.inner
            .client_for(url, source, None, RedirectMode::Disabled, Protocols::Http1)
    }

    pub async fn client_via(
        &self,
        route: Route,
        url: &url::Url,
    ) -> Result<reqwest::Client, String> {
        self.ready().await?;
        self.inner.client_for(
            url,
            None,
            Some(route),
            RedirectMode::Follow,
            Protocols::Http1,
        )
    }

    pub async fn builder_for(
        &self,
        url: &url::Url,
        source: Option<&str>,
        route: Option<Route>,
    ) -> Result<reqwest::ClientBuilder, String> {
        self.ready().await?;
        let key = self.inner.key_for(url, source, route)?;
        let builder = build(&key, Protocols::Http1)?;
        Ok(if self.is_server() {
            builder.redirect(guarded_redirects())
        } else {
            builder
        })
    }

    pub fn proxy_settings(&self) -> Value {
        self.inner.state.read().settings.to_json()
    }

    pub fn current_settings(&self) -> ProxySettings {
        self.inner.state.read().settings.clone()
    }

    pub fn network_snapshot(&self) -> Value {
        self.inner.manager.snapshot()
    }

    pub fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        self.inner.changes.subscribe()
    }

    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.inner.shutdown.subscribe()
    }

    pub fn chrome_proxy_args(&self) -> Result<Vec<String>, String> {
        if self.is_server() {
            return self.server_browser_args();
        }
        let state = self.inner.state.read().clone();
        let args = chrome_args(&state.settings, state.router_port, self.inner.lab)?;
        if !state.settings.bypass_tun
            && !state.settings.user.is_empty()
            && !self.inner.warned_chrome_auth.swap(true, Ordering::SeqCst)
        {
            log("[proxy] Chrome cannot use proxy credentials; browser traffic uses the proxy without auth.");
        }
        Ok(args)
    }

    pub async fn probe_reachable(&self) -> bool {
        self.inner.probe_reachable().await
    }

    pub async fn source_routes(&self) -> Result<Value, String> {
        source_routes().await
    }

    pub async fn apply(&self, raw: &Value) -> Result<Value, String> {
        self.inner.keep_saved_row.store(false, Ordering::SeqCst);
        self.inner.apply(raw.clone()).await
    }

    pub async fn set_auto_proxy(&self, enabled: bool) -> Result<Value, String> {
        let mut raw = self.proxy_settings();
        raw["enabled"] = json!(enabled);
        raw["autoDetect"] = json!(enabled);
        raw["bypassTun"] = json!(enabled);
        raw["directInterface"] = json!("");
        self.inner.keep_saved_row.store(false, Ordering::SeqCst);
        self.inner.apply(raw).await
    }

    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        self.inner.browser_guard.lock().take();
        let _ = self.inner.shutdown.send_replace(true);
        let (relay, router) = self.inner.manager.close_handles(|| {
            let mut state = self.inner.state.write();
            state.relay = None;
            state.router_port = 0;
            self.inner.clients.lock().clear();
        });
        if let Some(relay) = relay {
            relay.close();
        }
        if let Some(router) = router {
            router.close();
        }
    }
}

impl Default for Net {
    fn default() -> Self {
        Self::new()
    }
}

fn lab_mode() -> bool {
    std::env::var("TBOT_TEST_DATA_DIR")
        .map(|v| !v.is_empty())
        .unwrap_or(false)
}

async fn startup(inner: &Arc<Inner>, db: &Arc<super::db::Db>) -> Result<(), String> {
    db.ready().await?;
    if inner.server {
        return server::start(inner).await;
    }

    let test_settings = std::env::var("TBOT_TEST_PROXY_SETTINGS")
        .ok()
        .filter(|_| inner.lab);
    let parsed = if let Some(settings) = &inner.startup_override {
        settings.to_json()
    } else {
        let raw = match test_settings {
            Some(value) => Some(value),
            None => db.get_setting(PROXY_SETTINGS_KEY).await?,
        };
        match raw.map(|text| serde_json::from_str::<Value>(&text)) {
            Some(Ok(value)) => value,
            Some(Err(_)) => {
                inner.keep_saved_row.store(true, Ordering::SeqCst);
                log("[proxy] Saved proxy settings could not be read; using defaults until new settings are saved. The saved row is left unchanged.");
                Value::Null
            }
            None => Value::Null,
        }
    };
    let applied = inner.apply(settings::normalize(&parsed).to_json()).await?;
    if inner.closed.load(Ordering::SeqCst) {
        return Err("Engine shutting down".into());
    }
    if !inner.lab {
        manager::watch(inner);
    }
    let applied = settings::normalize(&applied["settings"]);
    if applied.enabled {
        let probe = inner.clone();
        tokio::spawn(async move {
            if !probe.probe_reachable().await {
                log(format!(
                    "[proxy] {}:{} unreachable — outbound traffic will fail until the proxy is up (F3 → Settings → Network to change).",
                    applied.host, applied.port
                ));
            }
        });
    }
    Ok(())
}

impl Inner {
    async fn ready(&self) -> Result<(), String> {
        let mut receiver = self.startup.subscribe();
        loop {
            match receiver.borrow_and_update().clone() {
                Startup::Ready => return Ok(()),
                Startup::Failed(message) => return Err(format!("Network setup failed: {message}")),
                Startup::Pending => {}
            }
            if receiver.changed().await.is_err() {
                return Err("TBot is closing.".into());
            }
        }
    }

    fn transport(&self, url: &url::Url, source: Option<&str>, route: Option<Route>) -> Transport {
        let settings = self.state.read().settings.clone();
        let forced = self.alist_bind_ip.read().clone();
        routing::choose(url, source, route, &settings, self.lab, || {
            self.lan_address(forced, adapters::find_direct_ipv4_address)
        })
    }

    fn lan_address(
        &self,
        forced: Option<String>,
        find: impl FnOnce(Option<&str>) -> Option<String>,
    ) -> Option<String> {
        let mut cached = self.lan_address.lock();
        if let Some((key, address, read)) = cached.as_ref() {
            if *key == forced && read.elapsed() < LAN_ADDRESS_TTL {
                return address.clone();
            }
        }
        let address = find(forced.as_deref());
        *cached = Some((forced, address.clone(), std::time::Instant::now()));
        address
    }

    fn key_for(
        &self,
        url: &url::Url,
        source: Option<&str>,
        route: Option<Route>,
    ) -> Result<ClientKey, String> {
        if self.server {
            return server::route(url);
        }

        let allow_lan =
            self.lab || local_target(url) || source == Some("AList") || route == Some(Route::Lan);
        Ok(match self.transport(url, source, route) {
            Transport::Plain => {
                if allow_lan {
                    ClientKey::Plain
                } else {
                    ClientKey::PublicPlain
                }
            }
            Transport::Bound(address) => {
                if allow_lan {
                    ClientKey::Bound(address)
                } else {
                    ClientKey::PublicBound(address)
                }
            }
            Transport::Proxy => {
                ClientKey::Proxy(settings::proxy_url_for(&self.state.read().settings))
            }

            Transport::Relay => {
                let (port, generation) = self
                    .state
                    .read()
                    .relay
                    .ok_or_else(|| DIRECT_UNAVAILABLE.to_string())?;
                if allow_lan {
                    ClientKey::Relay(port, generation)
                } else {
                    ClientKey::PublicRelay(port, generation)
                }
            }
        })
    }

    fn client_for(
        &self,
        url: &url::Url,
        source: Option<&str>,
        route: Option<Route>,
        redirects: RedirectMode,
        protocols: Protocols,
    ) -> Result<reqwest::Client, String> {
        let route_key = self.key_for(url, source, route)?;

        if route == Some(Route::Lan) {
            relay::allow_slow_answers(url.host_str().unwrap_or(""));
        }

        let protocols = pool_protocols(url, matches!(route_key, ClientKey::Proxy(_)), protocols);
        let key = (route_key, redirects, protocols);

        let mut clients = self.clients.lock();
        if let Some(client) = clients.get(&key) {
            return Ok(client.clone());
        }
        let builder = build(&key.0, protocols)?;
        let builder = match redirects {
            RedirectMode::Follow => builder.redirect(guarded_redirects()),
            RedirectMode::Disabled => builder.redirect(reqwest::redirect::Policy::none()),
        };
        let client = builder.build().map_err(|e| e.to_string())?;
        clients.insert(key, client.clone());
        Ok(client)
    }

    fn browser_route_endpoint(&self, url: &url::Url) -> Result<Endpoint, String> {
        let state = self.state.read();
        if routing::browser_goes_direct(url, self.lab) {
            if let Some((port, _)) = state.relay {
                return Ok(Endpoint::relay(port));
            }
            if !state.settings.bypass_tun {
                return Ok(router::direct_endpoint());
            }
            return Err("Direct connection unavailable".to_string());
        }
        let s = &state.settings;
        Ok(Endpoint {
            kind: s.kind.clone(),
            host: s.host.clone(),
            port: s.port,
            user: s.user.clone(),
            pass: s.pass.clone(),
        })
    }

    async fn probe_reachable(&self) -> bool {
        let (host, port) = {
            let s = &self.state.read().settings;
            (s.host.clone(), s.port)
        };
        matches!(
            tokio::time::timeout(
                Duration::from_millis(1500),
                tokio::net::TcpStream::connect((host.as_str(), port))
            )
            .await,
            Ok(Ok(_))
        )
    }

    fn apply_settings(&self, settings: ProxySettings) {
        self.state.write().settings = settings;
        self.clients.lock().retain(|(route, _, _), _| {
            matches!(
                route,
                ClientKey::Plain
                    | ClientKey::PublicPlain
                    | ClientKey::Bound(_)
                    | ClientKey::PublicBound(_)
            )
        });
    }

    fn publish(&self, relay: Option<(u16, u64)>, router_port: u16) {
        let mut state = self.state.write();
        if state.relay != relay {
            self.clients.lock().retain(|(route, _, _), _| {
                !matches!(route, ClientKey::Relay(_, _) | ClientKey::PublicRelay(_, _))
            });
        }
        state.relay = relay;
        state.router_port = router_port;
    }
}

fn source_protocols(backup: bool) -> Protocols {
    if backup {
        Protocols::NegotiatedBackup
    } else {
        Protocols::Negotiated
    }
}

fn pool_protocols(url: &url::Url, proxied: bool, requested: Protocols) -> Protocols {
    if requested == Protocols::Http1
        && matches!(
            url.host_str(),
            Some("api.themoviedb.org" | "image.tmdb.org")
        )
    {
        Protocols::Tmdb
    } else if proxied {
        requested
    } else {
        Protocols::Http1
    }
}

fn build(key: &ClientKey, protocols: Protocols) -> Result<reqwest::ClientBuilder, String> {
    let base = match protocols {
        Protocols::Http1 => base_builder(),
        Protocols::Tmdb => base_builder().pool_idle_timeout(Duration::from_secs(300)),
        Protocols::Negotiated | Protocols::NegotiatedBackup => source_builder(),
    };

    Ok(match key {
        ClientKey::Plain => base.no_proxy(),
        ClientKey::PublicPlain => base
            .no_proxy()
            .dns_resolver(std::sync::Arc::new(dns_guard::PublicDns)),
        ClientKey::PublicBound(address) => {
            let ip: std::net::IpAddr = address
                .parse()
                .map_err(|_| "Invalid ALIST_BIND_IP address".to_string())?;
            base.no_proxy()
                .local_address(ip)
                .dns_resolver(std::sync::Arc::new(dns_guard::PublicDns))
        }
        ClientKey::Bound(address) => {
            let ip: std::net::IpAddr = address
                .parse()
                .map_err(|_| "Invalid ALIST_BIND_IP address".to_string())?;
            base.no_proxy().local_address(ip)
        }
        ClientKey::Relay(port, _) => {
            let auth = reqwest::header::HeaderValue::from_str(&relay::LAN_AUTH)
                .map_err(|e| e.to_string())?;
            let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{port}"))
                .map_err(|e| e.to_string())?
                .custom_http_auth(auth);
            base.proxy(proxy)
        }
        ClientKey::PublicRelay(port, _) => base.proxy(
            reqwest::Proxy::all(format!("http://127.0.0.1:{port}")).map_err(|e| e.to_string())?,
        ),
        ClientKey::Proxy(url) => {
            base.proxy(reqwest::Proxy::all(url.as_str()).map_err(|e| e.to_string())?)
        }
    })
}

pub fn chrome_args(
    settings: &ProxySettings,
    router_port: u16,
    lab: bool,
) -> Result<Vec<String>, String> {
    if settings.bypass_tun {
        if router_port == 0 {
            return Err("Direct connection is not ready for browser sources".into());
        }
        return Ok(vec![
            format!("--proxy-server=http://127.0.0.1:{router_port}"),
            "--proxy-bypass-list=<-loopback>".into(),
            "--disable-quic".into(),
        ]);
    }

    if !settings.enabled && lab {
        return Ok(vec!["--no-proxy-server".into()]);
    }
    let scheme = if settings.is_socks() {
        "socks5"
    } else {
        "http"
    };
    let mut bypass =
        "--proxy-bypass-list=*.115.com;*.qq.com;localhost;127.0.0.1;<local>".to_string();
    if !lab {
        for domain in routing::direct_browser_hosts() {
            bypass.push_str(&format!(";{domain};*.{domain}"));
        }
    }
    Ok(vec![
        format!(
            "--proxy-server={scheme}://{}:{}",
            settings::bracket_host(&settings.host),
            settings.port
        ),
        bypass,
    ])
}

pub async fn source_routes() -> Result<Value, String> {
    let names = super::shared::call("source-catalog.SOURCE_NAMES", json!([])).await?;
    let local = super::shared::call("source-catalog.LOCAL_SOURCES", json!([])).await?;
    Ok(source_routes_from(&names, &local))
}

pub fn source_routes_from(names: &Value, local: &Value) -> Value {
    let local: Vec<&str> = local
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut out = serde_json::Map::new();
    for name in names
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default()
    {
        let primary = if local.contains(&name) {
            "local"
        } else {
            match routing::source_route(name) {
                Some(Route::Proxy) => "proxy",
                Some(_) => "direct",
                None => "unknown",
            }
        };
        let mode = if matches!(name, "BitSearch API" | routing::FILMPARSER_SOURCE) {
            "dual"
        } else {
            primary
        };
        let label = match (mode, primary) {
            ("dual", "proxy") => "Proxy + Direct",
            ("dual", _) => "Direct + Proxy",
            ("local", _) => "Local",
            ("direct", _) => "Direct",
            ("proxy", _) => "Proxy",
            _ => "Unavailable",
        };
        let description = match name {
            "BitSearch API" => "Seeders and size use the saved proxy first. Direct is tried only when the proxy cannot be reached (not after a timeout), within the same request deadline.",
            routing::FILMPARSER_SOURCE => "Searches and release lists connect directly, with a copy through the saved proxy when direct fails or is slow. Sign-in uses the saved proxy.",
            _ => match mode {
                "local" => "Searches the saved local index.",
                "direct" => "Source requests connect directly, with no proxy fallback.",
                "proxy" => "Source requests use the saved proxy, with no direct fallback.",
                _ => "Connection information is unavailable.",
            },
        };
        out.insert(
            name.to_string(),
            json!({ "mode": mode, "primary": primary, "label": label, "description": description }),
        );
    }
    Value::Object(out)
}
