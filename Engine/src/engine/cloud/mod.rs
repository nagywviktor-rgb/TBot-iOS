pub mod api;
pub mod cookies;
pub mod cooldown;
pub mod http;
pub mod jsv;
pub mod routes;
pub mod safety;
pub mod save_ops;
pub mod session;
pub mod task_list;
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

#[derive(Clone, Debug, Default)]
pub struct Ctx {
    pub owner: Option<String>,
}

pub type FolderLookup = futures::future::Shared<BoxFuture<'static, Result<String, CloudError>>>;
pub type ClientFor =
    Arc<dyn Fn(url::Url) -> BoxFuture<'static, Result<reqwest::Client, String>> + Send + Sync>;
pub type Now = Arc<dyn Fn() -> i64 + Send + Sync>;

pub struct Setup {
    pub client_for: ClientFor,
    pub base: Option<String>,
    pub cookies_file: PathBuf,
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
    let cloud_engine = weak.clone();
    let cookies_file = engine.paths.engine.join("115cookies.json");
    engine
        .ext(move || {
            let client_for: ClientFor = Arc::new(move |url: url::Url| {
                let weak = weak.clone();
                Box::pin(async move {
                    let engine = weak
                        .upgrade()
                        .ok_or_else(|| "TBot is closing.".to_string())?;

                    engine.net.client(&url).await
                })
            });
            let mut cloud = Cloud::new(Setup {
                client_for,
                base: None,
                cookies_file,
                now: Arc::new(cooldown::system_now),
                pacing: true,
            });
            Arc::get_mut(&mut cloud)
                .expect("new cloud is unshared")
                .engine = cloud_engine;
            Holder(cloud)
        })
        .0
        .clone()
}
