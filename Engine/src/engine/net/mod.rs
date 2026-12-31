mod dns_guard;

use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

pub const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RedirectMode {
    Follow,
    Disabled,
    BitSearch { authenticated: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Protocols {
    Http1,
    Tmdb,
    Negotiated,
    NegotiatedBackup,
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

fn same_site(first: &url::Url, next: &url::Url) -> bool {
    let host = |u: &url::Url| u.host_str().unwrap_or("").to_ascii_lowercase();
    let (a, b) = (host(first), host(next));
    let same_host = a == b
        || a.strip_prefix("www.") == Some(b.as_str())
        || b.strip_prefix("www.") == Some(a.as_str());
    let scheme_ok =
        first.scheme() == next.scheme() || (first.scheme() == "http" && next.scheme() == "https");
    let port_ok = first.port_or_known_default() == next.port_or_known_default()
        || (first.scheme() != next.scheme() && next.port().is_none());
    same_host && scheme_ok && port_ok && next.username().is_empty() && next.password().is_none()
}

fn bitsearch_redirects(authenticated: bool) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        let mut next = attempt.url().clone();
        next.set_fragment(None);
        let repeated = attempt.previous().iter().any(|p| {
            let mut p = p.clone();
            p.set_fragment(None);
            p == next
        });
        if repeated {
            attempt.error("TBOT_BITSEARCH_REDIRECT_LOOP")
        } else if !attempt.previous().first().is_some_and(|first| {
            same_site(first, attempt.url())
                && (!authenticated || first.origin() == attempt.url().origin())
        }) {
            attempt.error("BitSearch redirected to another site")
        } else if attempt.previous().len() > 21 {
            attempt.error("too many redirects")
        } else {
            attempt.follow()
        }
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

struct Inner {
    startup: watch::Sender<Startup>,
    clients: Mutex<HashMap<(ClientKey, RedirectMode, Protocols), reqwest::Client>>,
    alist_bind_ip: Option<String>,
}

pub struct Net {
    inner: Arc<Inner>,
}

impl Net {
    pub fn new(alist_bind_ip: Option<String>) -> Self {
        let (startup, _) = watch::channel(Startup::Pending);
        Net {
            inner: Arc::new(Inner {
                startup,
                clients: Mutex::new(HashMap::new()),
                alist_bind_ip: alist_bind_ip.filter(|ip| !ip.trim().is_empty()),
            }),
        }
    }

    pub fn start(&self, db: Arc<super::db::Db>) {
        let inner = self.inner.clone();
        crate::engine::runtime::spawn(async move {
            let status = match db.ready().await {
                Ok(()) => Startup::Ready,
                Err(message) => Startup::Failed(message),
            };
            let _ = inner.startup.send_replace(status);
        });
    }

    pub async fn ready(&self) -> Result<(), String> {
        let mut receiver = self.inner.startup.subscribe();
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

    pub async fn client(&self, url: &url::Url) -> Result<reqwest::Client, String> {
        self.pool(url, RedirectMode::Follow, Protocols::Http1).await
    }

    pub async fn client_no_redirects(&self, url: &url::Url) -> Result<reqwest::Client, String> {
        self.pool(url, RedirectMode::Disabled, Protocols::Http1)
            .await
    }

    pub async fn source_client(
        &self,
        url: &url::Url,
        backup: bool,
    ) -> Result<reqwest::Client, String> {
        self.pool(url, RedirectMode::Follow, source_protocols(backup))
            .await
    }

    pub async fn source_client_no_redirects(
        &self,
        url: &url::Url,
    ) -> Result<reqwest::Client, String> {
        self.pool(url, RedirectMode::Disabled, Protocols::Negotiated)
            .await
    }

    // Only the AList transport can opt into a configured LAN interface.
    pub async fn alist_client(&self, api: bool) -> Result<reqwest::Client, String> {
        self.ready().await?;
        let key = self
            .inner
            .alist_bind_ip
            .clone()
            .map_or(ClientKey::Plain, ClientKey::Bound);
        let redirects = if api {
            RedirectMode::Disabled
        } else {
            RedirectMode::Follow
        };
        self.inner.client_for(key, redirects, Protocols::Http1)
    }

    pub(crate) async fn bitsearch_client(
        &self,
        url: &url::Url,
        authenticated: bool,
    ) -> Result<reqwest::Client, String> {
        // API keys are attached to individual requests. The pool retains only the redirect policy.
        self.pool(
            url,
            RedirectMode::BitSearch { authenticated },
            Protocols::Http1,
        )
        .await
    }

    async fn pool(
        &self,
        url: &url::Url,
        redirects: RedirectMode,
        protocols: Protocols,
    ) -> Result<reqwest::Client, String> {
        self.ready().await?;
        if local_target(url) {
            self.inner
                .client_for(ClientKey::Plain, redirects, Protocols::Http1)
        } else {
            self.inner.client_for(
                ClientKey::PublicPlain,
                redirects,
                pool_protocols(url, protocols),
            )
        }
    }

    #[cfg(test)]
    pub fn close(&self) {
        self.inner.clients.lock().clear();
    }
}

impl Inner {
    fn client_for(
        &self,
        route_key: ClientKey,
        redirects: RedirectMode,
        protocols: Protocols,
    ) -> Result<reqwest::Client, String> {
        let key = (route_key, redirects, protocols);

        let mut clients = self.clients.lock();
        if let Some(client) = clients.get(&key) {
            return Ok(client.clone());
        }
        let builder = build(&key.0, protocols)?;
        let builder = match redirects {
            RedirectMode::Follow => builder.redirect(guarded_redirects()),
            RedirectMode::BitSearch { authenticated } => {
                builder.redirect(bitsearch_redirects(authenticated))
            }
            RedirectMode::Disabled => builder.redirect(reqwest::redirect::Policy::none()),
        };
        let client = builder.build().map_err(|e| e.to_string())?;
        clients.insert(key, client.clone());
        Ok(client)
    }
}

fn source_protocols(backup: bool) -> Protocols {
    if backup {
        Protocols::NegotiatedBackup
    } else {
        Protocols::Negotiated
    }
}

fn pool_protocols(url: &url::Url, requested: Protocols) -> Protocols {
    if requested == Protocols::Http1
        && matches!(
            url.host_str(),
            Some("api.themoviedb.org" | "image.tmdb.org")
        )
    {
        Protocols::Tmdb
    } else if url.scheme() == "https" && !local_target(url) {
        requested
    } else {
        Protocols::Http1
    }
}

fn build(key: &ClientKey, protocols: Protocols) -> Result<reqwest::ClientBuilder, String> {
    let base = match protocols {
        Protocols::Http1 => base_builder(),
        Protocols::Tmdb => base_builder().pool_idle_timeout(Duration::from_secs(300)),
        Protocols::Negotiated => source_builder(),
        // The independent backup pool keeps a known-compatible HTTP/1 transport.
        Protocols::NegotiatedBackup => base_builder(),
    };

    Ok(match key {
        ClientKey::Plain => base.no_proxy(),
        ClientKey::PublicPlain => base.no_proxy().dns_resolver(Arc::new(dns_guard::PublicDns)),
        ClientKey::Bound(address) => {
            let ip: std::net::IpAddr = address
                .parse()
                .map_err(|_| "Invalid ALIST_BIND_IP address".to_string())?;
            base.no_proxy().local_address(ip)
        }
    })
}

#[cfg(test)]
mod pool_tests {
    use super::*;
    use url::Url;
    #[tokio::test]
    async fn alist_binding_is_separate_from_public_search() {
        let net = Net::new(Some("127.0.0.1".into()));
        net.inner.startup.send_replace(Startup::Ready);
        net.alist_client(true).await.unwrap();
        net.alist_client(false).await.unwrap();
        let url = Url::parse("https://example.invalid/search").unwrap();
        net.source_client(&url, false).await.unwrap();
        let pools = net.inner.clients.lock();
        for redirects in [RedirectMode::Disabled, RedirectMode::Follow] {
            assert!(pools.contains_key(&(
                ClientKey::Bound("127.0.0.1".into()),
                redirects,
                Protocols::Http1
            )));
        }
        assert!(pools.contains_key(&(
            ClientKey::PublicPlain,
            RedirectMode::Follow,
            Protocols::Negotiated
        )));
    }

    #[tokio::test]
    async fn separate_only_distinct_transport_and_redirect_policies() {
        let net = Net::new(None);
        net.inner.startup.send_replace(Startup::Ready);
        let url = Url::parse("https://example.invalid/search").unwrap();
        for _ in 0..2 {
            for backup in [false, true] {
                net.source_client(&url, backup).await.unwrap();
            }
            net.bitsearch_client(&url, true).await.unwrap();
            net.bitsearch_client(&url, false).await.unwrap();
        }
        assert_eq!(net.inner.clients.lock().len(), 4);
        net.alist_client(false).await.unwrap();
        assert!(net.inner.clients.lock().contains_key(&(
            ClientKey::Plain,
            RedirectMode::Follow,
            Protocols::Http1
        )));
        assert_eq!(
            pool_protocols(
                &Url::parse("https://api.themoviedb.org/").unwrap(),
                Protocols::Http1
            ),
            Protocols::Tmdb
        );
        assert_eq!(
            pool_protocols(&url, Protocols::Negotiated),
            Protocols::Negotiated
        );
        assert_eq!(
            pool_protocols(&url, Protocols::NegotiatedBackup),
            Protocols::NegotiatedBackup
        );
        assert!(!same_site(
            &url,
            &url.join("https://example.invalid:444/path").unwrap()
        ));
        assert!(!same_site(
            &url,
            &url.join("http://example.invalid/path").unwrap()
        ));
        assert!(!same_site(
            &url,
            &url.join("https://example.invalid.bad/path").unwrap()
        ));
        assert!(same_site(&url, &url.join("/other").unwrap()));
        net.close();
        assert!(net.inner.clients.lock().is_empty());
    }
}
