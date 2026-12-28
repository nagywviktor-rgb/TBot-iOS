use super::adapters::Adapter;
use super::detect::Detection;
use super::relay::RelayHandle;
use super::router::{RouteFor, RouterHandle};
use super::settings::{self, ProxySettings};
use super::{Inner, PROXY_SETTINGS_KEY};
use crate::engine::db::Db;
use futures::future::BoxFuture;
use once_cell::sync::OnceCell;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

pub(crate) trait Hooks: Send + Sync {
    fn detect_proxy(&self) -> BoxFuture<'static, Detection>;
    fn interfaces(&self) -> BoxFuture<'static, Result<Vec<Adapter>, String>>;
    fn start_relay(
        &self,
        interface_id: String,
        on_exit: Box<dyn FnOnce() + Send>,
    ) -> BoxFuture<'static, Result<RelayHandle, String>>;
    fn start_router(&self, route_for: RouteFor)
        -> BoxFuture<'static, Result<RouterHandle, String>>;
    fn fingerprint(&self) -> String;
    fn persist(
        &self,
        db: Option<Arc<Db>>,
        settings: ProxySettings,
    ) -> BoxFuture<'static, Result<(), String>>;
}

#[derive(Default)]
pub(crate) struct RealHooks;

impl Hooks for RealHooks {
    fn detect_proxy(&self) -> BoxFuture<'static, Detection> {
        Box::pin(super::detect::detect_proxy())
    }
    fn interfaces(&self) -> BoxFuture<'static, Result<Vec<Adapter>, String>> {
        Box::pin(async {
            tokio::task::spawn_blocking(super::adapters::physical_adapters)
                .await
                .map_err(|e| e.to_string())?
        })
    }
    fn start_relay(
        &self,
        interface_id: String,
        on_exit: Box<dyn FnOnce() + Send>,
    ) -> BoxFuture<'static, Result<RelayHandle, String>> {
        Box::pin(async move { super::relay::start(&interface_id, on_exit).await })
    }
    fn start_router(
        &self,
        route_for: RouteFor,
    ) -> BoxFuture<'static, Result<RouterHandle, String>> {
        Box::pin(async move {
            super::router::start(route_for, Duration::from_secs(15), 64)
                .await
                .map_err(|e| e.to_string())
        })
    }
    fn fingerprint(&self) -> String {
        super::adapters::fingerprint()
    }
    fn persist(
        &self,
        db: Option<Arc<Db>>,
        settings: ProxySettings,
    ) -> BoxFuture<'static, Result<(), String>> {
        Box::pin(async move {
            let db = db.ok_or_else(|| "The local library is not open.".to_string())?;
            let text = serde_json::to_string(&settings).map_err(|e| e.to_string())?;
            db.save_setting(PROXY_SETTINGS_KEY, &text).await
        })
    }
}

#[derive(Clone, Debug, Serialize)]
struct ProxyStatus {
    state: String,
    message: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DirectStatus {
    state: String,
    message: String,
    interfaces: Vec<Adapter>,
    selected_interface: String,
}

#[derive(Clone, Debug, Serialize)]
struct Network {
    proxy: ProxyStatus,
    direct: DirectStatus,
}

fn manual() -> ProxyStatus {
    ProxyStatus {
        state: "manual".into(),
        message: "Using the saved proxy address.".into(),
    }
}

impl Default for Network {
    fn default() -> Self {
        Network {
            proxy: manual(),
            direct: DirectStatus {
                state: "disabled".into(),
                message: "TUN bypass is off.".into(),
                interfaces: vec![],
                selected_interface: String::new(),
            },
        }
    }
}

#[derive(Default)]
struct Conn {
    relay: Option<(RelayHandle, u64)>,
    router: Option<RouterHandle>,
    closed: bool,
}

pub(crate) struct Manager {
    hooks: Box<dyn Hooks>,
    db: OnceCell<Arc<Db>>,
    configure_lock: tokio::sync::Mutex<()>,
    handles: Mutex<Conn>,
    network: Mutex<Network>,
    last_fingerprint: Mutex<Option<String>>,
    generation: AtomicU64,
    auto_retry: Mutex<AutoRetry>,
}

#[derive(Default)]
struct AutoRetry {
    failures: u32,
    next: Option<Instant>,
}

impl AutoRetry {
    fn due(&self, now: Instant) -> bool {
        self.next.is_none_or(|next| now >= next)
    }

    fn failed(&mut self, now: Instant) {
        self.failures = (self.failures + 1).min(4);
        self.next = Some(now + Duration::from_secs(15) * (1 << self.failures));
    }
}

impl Manager {
    pub fn new(hooks: Box<dyn Hooks>) -> Self {
        Manager {
            hooks,
            db: OnceCell::new(),
            configure_lock: tokio::sync::Mutex::new(()),
            handles: Mutex::new(Conn::default()),
            network: Mutex::new(Network::default()),
            last_fingerprint: Mutex::new(None),
            generation: AtomicU64::new(0),
            auto_retry: Mutex::new(AutoRetry::default()),
        }
    }

    pub fn attach_db(&self, db: Arc<Db>) {
        let _ = self.db.set(db);
    }

    pub fn snapshot(&self) -> Value {
        serde_json::to_value(&*self.network.lock()).unwrap_or(Value::Null)
    }

    pub fn close_handles(
        &self,
        on_locked: impl FnOnce(),
    ) -> (Option<RelayHandle>, Option<RouterHandle>) {
        let mut conn = self.handles.lock();
        conn.closed = true;
        let relay = conn.relay.take().map(|(relay, _)| relay);
        let router = conn.router.take();
        on_locked();
        (relay, router)
    }
}

impl Inner {
    pub(super) async fn apply(self: &Arc<Self>, raw: Value) -> Result<Value, String> {
        let _guard = self.manager.configure_lock.lock().await;
        *self.manager.auto_retry.lock() = AutoRetry::default();
        configure(self, raw, true).await
    }

    fn result(&self) -> Value {
        json!({ "settings": self.state.read().settings.to_json(), "network": self.manager.snapshot() })
    }

    fn relay_port(conn: &Conn) -> Option<(u16, u64)> {
        conn.relay
            .as_ref()
            .filter(|(relay, _)| relay.is_alive())
            .map(|(relay, generation)| (relay.port, *generation))
    }
}

async fn configure(inner: &Arc<Inner>, raw: Value, explicit: bool) -> Result<Value, String> {
    if inner.closed.load(Ordering::SeqCst) {
        return Err("TBot is closing.".into());
    }
    let manager = &inner.manager;
    let previous = inner.state.read().settings.clone();
    let mut settings = settings::normalize(&raw);
    if settings.auto_detect {
        let found = manager.hooks.detect_proxy().await;
        if inner.closed.load(Ordering::SeqCst) {
            return Err("TBot is closing.".into());
        }
        let mut status = ProxyStatus {
            state: if found.ok { "detected" } else { "unavailable" }.into(),
            message: found.message.clone(),
        };
        match &found.found {
            Some((host, port, kind)) if found.ok => {
                let changed_endpoint =
                    settings.host != *host || settings.port != *port || settings.kind != *kind;
                settings.host = host.clone();
                settings.port = *port;
                settings.kind = kind.clone();
                if changed_endpoint {
                    settings.user.clear();
                    settings.pass.clear();
                }
            }
            _ => status.message.push_str(" Keeping the last saved endpoint."),
        }
        manager.network.lock().proxy = status;
    } else {
        manager.network.lock().proxy = manual();
    }

    let unchanged = !explicit && settings == previous;
    if inner.persist_settings && !inner.keep_saved_row.load(Ordering::SeqCst) && !unchanged {
        if inner.closed.load(Ordering::SeqCst) {
            return Err("TBot is closing.".into());
        }
        manager
            .hooks
            .persist(manager.db.get().cloned(), settings.clone())
            .await?;
        if inner.closed.load(Ordering::SeqCst) {
            return Err("TBot is closing.".into());
        }
    }
    if !unchanged {
        inner.apply_settings(settings.clone());
    }
    let fingerprint = manager.hooks.fingerprint();
    let relay_alive = manager
        .handles
        .lock()
        .relay
        .as_ref()
        .map(|(relay, _)| relay.is_alive())
        .unwrap_or(false);
    let reuse = settings.bypass_tun
        && relay_alive
        && previous.direct_interface == settings.direct_interface
        && manager.last_fingerprint.lock().as_deref() == Some(fingerprint.as_str());
    if reuse {
        if inner.closed.load(Ordering::SeqCst) {
            return Err("TBot is closing.".into());
        }
        return Ok(inner.result());
    }

    let old = {
        let mut conn = manager.handles.lock();
        if conn.closed {
            return Err("TBot is closing.".into());
        }
        let router_port = conn.router.as_ref().map(|r| r.port).unwrap_or(0);
        let old = conn.relay.take();
        inner.publish(None, router_port);
        old
    };
    if let Some((relay, _)) = old {
        relay.close();
    }
    let adapters = if settings.bypass_tun {
        manager.hooks.interfaces().await.unwrap_or_default()
    } else {
        manager.network.lock().direct.interfaces.clone()
    };
    if inner.closed.load(Ordering::SeqCst) {
        return Err("TBot is closing.".into());
    }
    manager.network.lock().direct = DirectStatus {
        state: "disabled".into(),
        message: "TUN bypass is off.".into(),
        interfaces: adapters,
        selected_interface: settings.direct_interface.clone(),
    };
    if settings.bypass_tun {
        let started: Result<(RelayHandle, u64), String> = async {
            let need_router = {
                let conn = manager.handles.lock();
                if conn.closed {
                    return Err("TBot is closing.".into());
                }
                conn.router.is_none()
            };
            if need_router {
                let weak: Weak<Inner> = Arc::downgrade(inner);
                let route_for: RouteFor = Arc::new(move |url: &url::Url| {
                    weak.upgrade()
                        .ok_or_else(|| "TBot is closing.".to_string())?
                        .browser_route_endpoint(url)
                });
                let router = manager.hooks.start_router(route_for).await?;
                let mut conn = manager.handles.lock();
                if conn.closed {
                    drop(conn);
                    router.close();
                    return Err("TBot is closing.".into());
                }
                conn.router = Some(router);
            }
            let generation = manager.generation.fetch_add(1, Ordering::SeqCst) + 1;
            let weak = Arc::downgrade(inner);
            let on_exit: Box<dyn FnOnce() + Send> = Box::new(move || {
                let Some(inner) = weak.upgrade() else { return };
                let conn = inner.manager.handles.lock();
                if conn.closed {
                    return;
                }
                if inner.state.read().relay.map(|(_, g)| g) != Some(generation) {
                    return;
                }
                let router = inner.state.read().router_port;
                inner.publish(None, router);
                let mut network = inner.manager.network.lock();
                network.direct.state = "unavailable".into();
                network.direct.message =
                    "Direct transport stopped. Direct requests are blocked until reconnection."
                        .into();
            });
            let relay = manager
                .hooks
                .start_relay(settings.direct_interface.clone(), on_exit)
                .await?;
            Ok((relay, generation))
        }
        .await;
        match started {
            Ok((relay, generation)) => {
                let mut conn = manager.handles.lock();
                if conn.closed {
                    drop(conn);
                    relay.close();
                    return Err("TBot is closing.".into());
                }
                let mut network = manager.network.lock();
                network.direct.state = "ready".into();
                network.direct.selected_interface = relay.interface.id.clone();
                network.direct.message = format!(
                    "Direct connections use {} ({}). DNS and connections are pinned to this adapter; unreachable sources report an error.",
                    relay.interface.name, relay.interface.address
                );
                conn.relay = Some((relay, generation));
            }
            Err(error) if inner.closed.load(Ordering::SeqCst) => {
                return Err(error);
            }
            Err(_) => {
                let mut network = manager.network.lock();
                network.direct.state = "unavailable".into();
                network.direct.message = "Could not start the direct connection. Check your physical adapter. Direct-source requests are blocked.".into();
            }
        }
    }
    {
        let conn = manager.handles.lock();
        if conn.closed {
            return Err("TBot is closing.".into());
        }
        inner.publish(
            Inner::relay_port(&conn),
            conn.router.as_ref().map(|r| r.port).unwrap_or(0),
        );
    }
    *manager.last_fingerprint.lock() = Some(manager.hooks.fingerprint());
    Ok(inner.result())
}

pub(super) async fn refresh(inner: &Arc<Inner>) {
    if inner.closed.load(Ordering::SeqCst) {
        return;
    }
    let settings = inner.state.read().settings.clone();
    if !settings.bypass_tun && !settings.auto_detect {
        return;
    }
    let changed = inner.manager.last_fingerprint.lock().as_deref()
        != Some(inner.manager.hooks.fingerprint().as_str());
    let mut retry = settings.bypass_tun && inner.state.read().relay.is_none();
    let mut detect_only = false;
    if !retry && settings.auto_detect {
        if !changed && !inner.manager.auto_retry.lock().due(Instant::now()) {
            return;
        }
        retry = inner.manager.network.lock().proxy.state == "unavailable"
            || !inner.probe_reachable().await;
        detect_only = retry;
    }
    if !changed && !retry {
        *inner.manager.auto_retry.lock() = AutoRetry::default();
        return;
    }
    let _guard = inner.manager.configure_lock.lock().await;
    if inner.closed.load(Ordering::SeqCst) {
        return;
    }
    let before = inner.state.read().clone();
    let current = before.settings.to_json();
    let configured = configure(inner, current, false).await;
    {
        let mut backoff = inner.manager.auto_retry.lock();
        if detect_only
            && !changed
            && (configured.is_err() || inner.manager.network.lock().proxy.state == "unavailable")
        {
            backoff.failed(Instant::now());
        } else {
            *backoff = AutoRetry::default();
        }
    }
    if configured.is_err() {
        return;
    }
    let after = inner.state.read().clone();
    let (b, a) = (&before.settings, &after.settings);
    if before.relay != after.relay
        || b.host != a.host
        || b.port != a.port
        || b.kind != a.kind
        || b.user != a.user
        || b.pass != a.pass
    {
        let _ = inner.changes.send(());
    }
}

pub(super) fn watch(inner: &Arc<Inner>) {
    let weak = Arc::downgrade(inner);
    let mut shutdown = inner.shutdown.subscribe();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(15),
            Duration::from_secs(15),
        );
        loop {
            tokio::select! {
                _ = shutdown.wait_for(|closed| *closed) => return,
                _ = interval.tick() => {}
            }
            let Some(inner) = weak.upgrade() else { return };
            refresh(&inner).await;
        }
    });
}
