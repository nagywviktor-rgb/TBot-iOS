use super::{
    dns_guard, local_target, manager, router, tunnel, ClientKey, Inner, Net, ProxySettings,
};
use std::sync::{atomic::Ordering, Arc};
use std::time::Duration;
use url::Url;

impl Net {
    pub fn for_server() -> Self {
        let mut net = Self::with_execution(Box::new(manager::RealHooks), false, false, None);
        Arc::get_mut(&mut net.inner)
            .expect("new network has one owner")
            .server = true;
        net
    }

    pub fn is_server(&self) -> bool {
        self.inner.server
    }

    pub(super) fn server_browser_args(&self) -> Result<Vec<String>, String> {
        let guard = self.inner.browser_guard.lock();
        let port = guard.as_ref().ok_or("Browser routing is not ready")?.port;
        Ok(vec![
            "--headless=new".into(),
            "--disable-gpu".into(),
            "--disable-background-networking".into(),
            "--disable-dev-shm-usage".into(),
            "--disable-quic".into(),
            "--disable-sync".into(),
            "--force-webrtc-ip-handling-policy=disable_non_proxied_udp".into(),
            "--remote-debugging-address=127.0.0.1".into(),
            "--proxy-bypass-list=<-loopback>".into(),
            format!("--proxy-server=http://127.0.0.1:{port}"),
        ])
    }
}

pub(super) fn route(url: &Url) -> Result<ClientKey, String> {
    if !matches!(url.scheme(), "https" | "http")
        || local_target(url)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Only public HTTP and HTTPS destinations are available on this server.".into());
    }
    Ok(ClientKey::PublicPlain)
}

pub(super) async fn start(inner: &Arc<Inner>) -> Result<(), String> {
    inner.apply_settings(ProxySettings {
        enabled: false,
        auto_detect: false,
        bypass_tun: false,
        ..Default::default()
    });
    let guard = router::start(
        Arc::new(|url| {
            route(url)?;
            if !matches!(url.port_or_known_default(), Some(80 | 443)) {
                return Err("Browser destination port unavailable".into());
            }
            Ok(tunnel::Endpoint {
                kind: "public".into(),
                ..router::direct_endpoint()
            })
        }),
        Duration::from_secs(12),
        64,
    )
    .await
    .map_err(|e| e.to_string())?;
    let mut slot = inner.browser_guard.lock();
    if inner.closed.load(Ordering::SeqCst) {
        return Err("Engine shutting down".into());
    }
    *slot = Some(guard);
    Ok(())
}

pub(super) async fn connect_public(host: &str, port: u16) -> std::io::Result<tunnel::Tunnel> {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let found = tokio::net::lookup_host((host, port)).await?;
    let addresses = dns_guard::public_addresses(found)?;
    let stream = tokio::net::TcpStream::connect(addresses.as_slice()).await?;
    let _ = stream.set_nodelay(true);
    Ok(tunnel::Prefixed::new(Vec::new(), stream))
}
