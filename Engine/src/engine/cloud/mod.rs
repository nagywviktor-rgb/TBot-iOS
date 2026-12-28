pub mod api;
pub mod bitrate;
pub mod cookies;
pub mod cooldown;
pub mod http;
pub mod jsv;
pub mod routes;
pub mod safety;
pub mod save_ops;
pub mod session;
pub mod share_lookup;
pub mod task_list;
pub mod tmdb;

use super::Shared;
use futures::future::BoxFuture;
use parking_lot::Mutex;

use std::path::PathBuf;
use std::sync::Arc;

pub use routes::routes;

#[derive(Clone, Debug, Default)]
pub struct CloudError {
    pub message: String,
    pub status: Option<u16>,
    pub code: Option<&'static str>,
    pub response: Option<u16>,
    pub retry_after: Option<String>,
}

impl CloudError {
    pub fn plain(message: impl Into<String>) -> Self {
        CloudError {
            message: message.into(),
            ..Default::default()
        }
    }
    pub fn status(message: impl Into<String>, status: u16) -> Self {
        CloudError {
            message: message.into(),
            status: Some(status),
            ..Default::default()
        }
    }
    pub fn changed(message: &str) -> Self {
        CloudError {
            message: message.into(),
            status: Some(409),
            code: Some(session::CHANGED_CODE),
            ..Default::default()
        }
    }
    pub fn is_cooldown(&self) -> bool {
        self.code == Some(cooldown::COOLDOWN_CODE)
    }
    pub fn rate_limited(&self) -> bool {
        matches!(self.response, Some(405 | 429))
    }
    pub fn timed_out(&self) -> bool {
        matches!(self.code, Some("ECONNABORTED" | "ETIMEDOUT"))
    }
}

impl std::fmt::Display for CloudError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Default)]
pub struct Abort {
    reason: Mutex<Option<String>>,
    notify: tokio::sync::Notify,
}

impl Abort {
    pub fn trigger(&self, reason: &str) {
        let mut r = self.reason.lock();
        if r.is_none() {
            *r = Some(reason.to_string());
        }
        drop(r);
        self.notify.notify_waiters();
    }
    pub fn aborted(&self) -> bool {
        self.reason.lock().is_some()
    }
    pub fn check(&self) -> Result<(), CloudError> {
        match self.reason.lock().clone() {
            Some(reason) => Err(CloudError {
                message: reason,
                code: Some("ABORT_ERR"),
                ..Default::default()
            }),
            None => Ok(()),
        }
    }
    pub async fn wait(&self) -> CloudError {
        loop {
            let notified = self.notify.notified();
            if let Err(e) = self.check() {
                return e;
            }
            notified.await;
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Ctx {
    pub owner: Option<String>,
}

impl Ctx {}

pub type FolderLookup = futures::future::Shared<BoxFuture<'static, Result<String, CloudError>>>;
pub type ClientFor =
    Arc<dyn Fn(url::Url) -> BoxFuture<'static, Result<reqwest::Client, String>> + Send + Sync>;
pub type Now = Arc<dyn Fn() -> i64 + Send + Sync>;

pub struct Setup {
    pub client_for: ClientFor,
    pub base: Option<String>,
    pub cookies_file: PathBuf,
    pub tmdb_token: Arc<dyn Fn() -> String + Send + Sync>,
    pub now: Now,
    pub pacing: bool,
}

pub struct Cloud {
    pub engine: std::sync::Weak<super::Engine>,
    pub setup: Setup,
    pub gate: cooldown::Gate,
    pub session: session::Session,
    pub state: Mutex<api::State>,
    pub folders: Mutex<std::collections::HashMap<String, FolderLookup>>,
    pub saves: save_ops::SaveOps,
    pub qr: Mutex<routes::QrState>,
    pub tmdb: tmdb::Breaker,
    pub runtimes: tmdb::Runtimes,
}

impl Cloud {
    pub fn new(setup: Setup) -> Arc<Cloud> {
        let now = setup.now.clone();
        let saves_now = setup.now.clone();
        Arc::new(Cloud {
            engine: std::sync::Weak::new(),
            gate: cooldown::Gate::new(Box::new(move || now())),
            session: session::Session::default(),
            state: Mutex::new(api::State::default()),
            folders: Mutex::new(Default::default()),
            saves: save_ops::SaveOps::new(saves_now, 1000),
            qr: Mutex::new(routes::QrState::default()),
            tmdb: tmdb::Breaker::default(),
            runtimes: tmdb::Runtimes::default(),
            setup,
        })
    }

    pub fn now(&self) -> i64 {
        (self.setup.now)()
    }

    fn account_changed(&self) {
        self.saves.clear();
        self.reset_account_state();
    }
}

struct Holder(Arc<Cloud>);

pub fn cloud(engine: &Shared) -> Arc<Cloud> {
    let weak = Arc::downgrade(engine);
    let subtitle_engine = weak.clone();
    let cookies_file = engine.paths.engine.join("115cookies.json");
    let token_engine = Arc::downgrade(engine);
    engine
        .ext(move || {
            let client_for: ClientFor = Arc::new(move |url: url::Url| {
                let weak = weak.clone();
                Box::pin(async move {
                    let engine = weak
                        .upgrade()
                        .ok_or_else(|| "TBot is closing.".to_string())?;

                    engine.net.client(&url, None).await
                })
            });
            let mut cloud = Cloud::new(Setup {
                client_for,
                base: None,
                cookies_file,
                tmdb_token: Arc::new(move || {
                    token_engine
                        .upgrade()
                        .map(|e| super::credentials::tmdb_read_token(&e))
                        .unwrap_or_default()
                }),
                now: Arc::new(cooldown::system_now),
                pacing: true,
            });
            Arc::get_mut(&mut cloud)
                .expect("new cloud is unshared")
                .engine = subtitle_engine;
            Holder(cloud)
        })
        .0
        .clone()
}
