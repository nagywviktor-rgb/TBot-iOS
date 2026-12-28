pub mod routes;
mod transport;

use super::Shared;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub use routes::routes;

pub const ACCOUNT_ORIGIN: &str = "https://account.guangyapan.com";
pub const API_ORIGIN: &str = "https://api.guangyapan.com";
pub const DOWNLOADS_FOLDER: &str = "\u{6765}\u{81ea}\u{ff1a}\u{4e91}\u{6dfb}\u{52a0}";
pub const TOKEN_FILE: &str = "guangya-token.json";

#[derive(Clone, Debug)]
pub struct Fail {
    pub status: u16,
    pub message: String,

    temporary: bool,
}

impl Fail {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Fail {
            status,
            message: message.into(),
            temporary: false,
        }
    }
    fn temporary(status: u16, message: impl Into<String>) -> Self {
        Fail {
            status,
            message: message.into(),
            temporary: true,
        }
    }
    fn signed_out() -> Self {
        Fail::new(401, "Sign in to Guangyapan.")
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Token {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
    #[serde(default)]
    pub sub: String,
    #[serde(default)]
    pub device_id: String,
}

#[derive(Clone, Debug)]
pub struct QrAttempt {
    pub device_code: String,
    pub expires_at: i64,
    pub interval_ms: i64,
    pub last_poll: i64,
}

#[derive(Default)]
pub struct Guangya {
    pub engine: std::sync::Weak<super::Engine>,
    pub file: PathBuf,
    token: Mutex<Option<Option<Token>>>,
    device_id: Mutex<String>,
    refresh: tokio::sync::Mutex<()>,

    reads: tokio::sync::OnceCell<reqwest::Client>,
    pub qr: Mutex<HashMap<String, QrAttempt>>,
    pub folder: tokio::sync::Mutex<Option<(String, String)>>,
    pub operations: Mutex<HashMap<String, Value>>,
    pub task_ids: Mutex<HashMap<String, String>>,
    pub progress: Mutex<HashMap<String, (f64, i64)>>,
    pub(super) assets_request: tokio::sync::Mutex<()>,
    pub assets: Mutex<Option<(i64, String, Value)>>,
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn random_hex(bytes: usize) -> String {
    use rand::RngCore;
    let mut buf = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

pub fn account_of(sub: &str) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "gy-{}",
        &hex::encode(Sha256::digest(format!("guangya:{sub}").as_bytes()))[..24]
    )
}

fn traceparent() -> String {
    format!("00-{}-{}-01", random_hex(16), random_hex(8))
}

impl Guangya {
    pub fn new(engine: std::sync::Weak<super::Engine>, file: PathBuf) -> Self {
        Guangya {
            engine,
            file,
            ..Default::default()
        }
    }

    pub fn token(&self) -> Option<Token> {
        let mut slot = self.token.lock();
        if slot.is_none() {
            let read = std::fs::read_to_string(&self.file)
                .ok()
                .and_then(|text| serde_json::from_str::<Token>(&text).ok())
                .filter(|t| !t.refresh_token.is_empty() || !t.access_token.is_empty());
            *slot = Some(read);
        }
        slot.clone().flatten()
    }

    pub fn device_id(&self) -> String {
        if let Some(id) = self.token().map(|t| t.device_id).filter(|d| !d.is_empty()) {
            return id;
        }
        let mut id = self.device_id.lock();
        if id.is_empty() {
            *id = random_hex(16);
        }
        id.clone()
    }

    pub fn session(&self) -> Option<String> {
        self.token().map(|t| {
            account_of(if t.sub.is_empty() {
                &t.refresh_token
            } else {
                &t.sub
            })
        })
    }

    fn store(&self, token: Option<Token>) -> Result<(), String> {
        let prev_session = self.session();
        match &token {
            Some(t) => {
                let text = serde_json::to_string_pretty(t).map_err(|e| e.to_string())?;
                crate::paths::write_replacing_private(&self.file, &text)
                    .map_err(|e| e.to_string())?;
            }
            None => {
                let _ = std::fs::remove_file(&self.file);
            }
        }
        let next_session = token.as_ref().map(|t| {
            account_of(if t.sub.is_empty() {
                &t.refresh_token
            } else {
                &t.sub
            })
        });
        *self.token.lock() = Some(token);
        if prev_session != next_session {
            self.account_changed();
        }
        Ok(())
    }

    fn account_changed(&self) {
        self.operations.lock().clear();
        self.task_ids.lock().clear();
        self.progress.lock().clear();
        *self.assets.lock() = None;
        if let Ok(mut folder) = self.folder.try_lock() {
            *folder = None;
        }
    }

    pub fn sign_out(&self) {
        let _ = self.store(None);
    }

    async fn client(&self, url: &str) -> Result<(reqwest::Client, url::Url), Fail> {
        let parsed = url::Url::parse(url).map_err(|e| Fail::new(500, e.to_string()))?;
        let engine = self
            .engine
            .upgrade()
            .ok_or_else(|| Fail::new(503, "TBot is closing."))?;
        let client = engine
            .net
            .client(&parsed, None)
            .await
            .map_err(|e| Fail::new(503, e))?;
        Ok((client, parsed))
    }

    async fn post(
        &self,
        url: &str,
        headers: &[(&str, String)],
        body: &Value,
        timeout_ms: u64,
    ) -> Result<(u16, Value), Fail> {
        let engine = self
            .engine
            .upgrade()
            .ok_or_else(|| Fail::new(503, "TBot is closing."))?;
        let budget = Duration::from_millis(timeout_ms);
        if engine.net.is_server() && transport::safe_read(url) {
            let parsed =
                url::Url::parse(url).map_err(|_| Fail::new(500, "Invalid Guangyapan address."))?;
            let client = self
                .reads
                .get_or_try_init(|| async {
                    engine
                        .net
                        .builder_for(&parsed, None, None)
                        .await
                        .map_err(|e| Fail::new(503, e))?
                        .connect_timeout(Duration::from_secs(5))
                        .pool_idle_timeout(Duration::from_secs(15))
                        .pool_max_idle_per_host(4)
                        .tcp_keepalive(Duration::from_secs(10))
                        .build()
                        .map_err(|_| Fail::new(503, "Could not open the Guangyapan connection."))
                })
                .await?;
            return transport::post_json(client, parsed, headers, body, budget, true).await;
        }
        let (client, parsed) = self.client(url).await?;
        transport::post_json(&client, parsed, headers, body, budget, false).await
    }

    fn client_id(&self) -> String {
        self.engine
            .upgrade()
            .map(|e| super::credentials::value(&e, "guangya", "clientID"))
            .unwrap_or_default()
    }

    fn account_headers(&self) -> Vec<(&'static str, String)> {
        vec![
            ("x-client-id", self.client_id()),
            ("x-device-id", self.device_id()),
        ]
    }

    pub async fn device_code(&self) -> Result<(String, QrAttempt), Fail> {
        if self.client_id().is_empty() {
            return Err(Fail::new(
                400,
                "Set the Guangyapan client ID in Settings first.",
            ));
        }
        let (status, body) = self
            .post(
                &format!("{ACCOUNT_ORIGIN}/v1/auth/device/code"),
                &self.account_headers(),
                &json!({ "client_id": self.client_id(), "scope": "user" }),
                15000,
            )
            .await?;
        let code = body["device_code"].as_str().unwrap_or_default().to_string();
        let url = body["verification_uri_complete"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if status >= 400 || code.is_empty() || !url.starts_with("https://") {
            return Err(Fail::new(
                502,
                format!(
                    "Guangyapan did not give a sign-in code ({}).",
                    error_text(&body, status)
                ),
            ));
        }
        let expires = body["expires_in"].as_i64().unwrap_or(120).clamp(30, 900);
        let interval = body["interval"].as_i64().unwrap_or(2).clamp(1, 10);
        Ok((
            url,
            QrAttempt {
                device_code: code,
                expires_at: now_ms() + expires * 1000,
                interval_ms: interval * 1000,
                last_poll: 0,
            },
        ))
    }

    pub async fn poll_device(&self, device_code: &str) -> Result<Option<Token>, Fail> {
        let body = json!({ "grant_type": "urn:ietf:params:oauth:grant-type:device_code", "device_code": device_code, "client_id": self.client_id() });
        let (status, answer) = self
            .post(
                &format!("{ACCOUNT_ORIGIN}/v1/auth/token"),
                &self.account_headers(),
                &body,
                15000,
            )
            .await?;
        if let Some(token) = self.token_from(&answer, None).await {
            return Ok(Some(token));
        }
        match answer["error"].as_str().unwrap_or_default() {
            "authorization_pending" | "slow_down" => Ok(None),
            "expired_token" => Err(Fail::new(410, "The sign-in code expired.")),
            "access_denied" => Err(Fail::new(403, "Sign-in was declined.")),
            _ => Err(Fail::new(
                502,
                format!(
                    "Guangyapan did not finish the sign-in ({}).",
                    error_text(&answer, status)
                ),
            )),
        }
    }

    async fn token_from(&self, answer: &Value, previous: Option<&Token>) -> Option<Token> {
        let access = answer["access_token"]
            .as_str()
            .filter(|s| !s.is_empty())?
            .to_string();
        let refresh = answer["refresh_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| previous.map(|p| p.refresh_token.clone()))
            .unwrap_or_default();
        let expires_in = answer["expires_in"].as_i64().unwrap_or(3600).max(60);
        let mut sub = answer["sub"]
            .as_str()
            .or_else(|| answer["user_id"].as_str())
            .unwrap_or_default()
            .to_string();
        if sub.is_empty() {
            sub = previous.map(|p| p.sub.clone()).unwrap_or_default();
        }
        if sub.is_empty() {
            let mut headers = self.account_headers();
            headers.push(("authorization", format!("Bearer {access}")));
            if let Ok((client, url)) = self.client(&format!("{ACCOUNT_ORIGIN}/v1/user/me")).await {
                let mut request = client.get(url).timeout(Duration::from_secs(15));
                for (k, v) in &headers {
                    request = request.header(*k, v);
                }
                if let Ok(response) = request.send().await {
                    if let Ok(me) = response.json::<Value>().await {
                        sub = me["sub"]
                            .as_str()
                            .or_else(|| me["id"].as_str())
                            .unwrap_or_default()
                            .to_string();
                    }
                }
            }
        }
        Some(Token {
            access_token: access,
            refresh_token: refresh,
            expires_at: now_ms() + expires_in * 1000,
            sub,
            device_id: self.device_id(),
        })
    }

    pub fn accept(&self, token: Token) -> Result<(), Fail> {
        self.store(Some(token))
            .map_err(|e| Fail::new(500, format!("Could not keep the Guangyapan sign-in: {e}")))
    }

    async fn access(&self, force: bool) -> Result<String, Fail> {
        let token = self.token().ok_or_else(Fail::signed_out)?;
        if !force && token.expires_at - now_ms() > 60_000 {
            return Ok(token.access_token);
        }
        let _guard = self.refresh.lock().await;

        let latest = self.token().ok_or_else(Fail::signed_out)?;
        if latest.access_token != token.access_token && latest.expires_at - now_ms() > 60_000 {
            return Ok(latest.access_token);
        }
        if latest.refresh_token.is_empty() {
            self.sign_out();
            return Err(Fail::new(401, "Guangyapan sign-in expired. Sign in again."));
        }
        let body = json!({ "grant_type": "refresh_token", "refresh_token": latest.refresh_token, "client_id": self.client_id() });
        let (status, answer) = self
            .post(
                &format!("{ACCOUNT_ORIGIN}/v1/auth/token"),
                &self.account_headers(),
                &body,
                15000,
            )
            .await?;
        match self.token_from(&answer, Some(&latest)).await {
            Some(fresh) => {
                let access = fresh.access_token.clone();
                self.accept(fresh)?;
                Ok(access)
            }

            None if status == 429 => Err(Fail::new(429, "Guangyapan is busy. Try again later.")),
            None if status == 401 || (status == 400 && answer["error"] == "invalid_grant") => {
                self.sign_out();
                Err(Fail::new(401, "Guangyapan sign-in expired. Sign in again."))
            }
            None => Err(Fail::temporary(
                502,
                "Guangyapan could not renew the session. Try again later.",
            )),
        }
    }

    pub async fn call(&self, path: &str, body: Value, timeout_ms: u64) -> Result<Value, Fail> {
        let mut forced = false;
        loop {
            let access = self.access(forced).await?;
            let headers = vec![
                ("authorization", format!("Bearer {access}")),
                ("dt", "4".to_string()),
                ("did", self.device_id()),
                ("x-device-id", self.device_id()),
                ("x-client-id", self.client_id()),
                ("traceparent", traceparent()),
            ];
            let (status, answer) = self
                .post(&format!("{API_ORIGIN}{path}"), &headers, &body, timeout_ms)
                .await?;
            if status == 401 {
                if forced {
                    self.sign_out();
                    return Err(Fail::new(401, "Guangyapan sign-in expired. Sign in again."));
                }
                forced = true;
                continue;
            }
            if status == 429 {
                return Err(Fail::new(
                    429,
                    "Guangyapan is rate-limiting. Wait a moment and try again.",
                ));
            }
            if transport::transient_status(status) {
                return Err(Fail::temporary(
                    502,
                    format!(
                        "Guangyapan is temporarily unavailable (HTTP {status}). Try again shortly."
                    ),
                ));
            }
            if status >= 400 {
                return Err(Fail::new(
                    502,
                    format!(
                        "Guangyapan answered {status} ({}).",
                        error_text(&answer, status)
                    ),
                ));
            }
            let code = answer.get("code").and_then(Value::as_i64).unwrap_or(0);
            if code != 0 {
                return Err(Fail::new(502, business_message(code, &answer)));
            }
            return Ok(answer);
        }
    }

    pub fn current_account(&self) -> Option<String> {
        self.session()
    }
}

fn error_text(body: &Value, status: u16) -> String {
    let text = body["error_description"]
        .as_str()
        .or_else(|| body["msg"].as_str())
        .or_else(|| body["error"].as_str())
        .unwrap_or_default();
    if text.is_empty() {
        format!("HTTP {status}")
    } else {
        text.chars().take(200).collect()
    }
}

fn business_message(code: i64, body: &Value) -> String {
    let msg = body["msg"].as_str().unwrap_or_default();
    match code {
        157 => "Guangyapan storage is full.".into(),
        354 => "Guangyapan's cloud-add limit was reached. Try again later.".into(),
        _ if msg.is_empty() => format!("Guangyapan refused the request (code {code})."),
        _ => format!(
            "Guangyapan: {} (code {code})",
            msg.chars().take(200).collect::<String>()
        ),
    }
}

struct Holder(Arc<Guangya>);

pub fn guangya(engine: &Shared) -> Arc<Guangya> {
    let weak = Arc::downgrade(engine);
    let file = engine.paths.engine.join(TOKEN_FILE);
    engine
        .ext(move || Holder(Arc::new(Guangya::new(weak, file))))
        .0
        .clone()
}
