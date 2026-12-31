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
    #[serde(default)]
    client_generation: String,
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
    current: Mutex<Option<Arc<Account>>>,
}

// A request keeps the account it started with, including its caches. Switching
// even to the same user creates a fresh generation. A token refresh does not.
#[derive(Default)]
struct Account {
    client: (String, String),
    token: Mutex<Option<Token>>,
    owner: Option<String>,
    session: Option<String>,
    device_id: Mutex<String>,
    refresh: tokio::sync::Mutex<()>,
    writes: tokio::sync::Mutex<()>,
    qr: Mutex<Option<(String, Option<QrAttempt>)>>,
    pub folder: tokio::sync::Mutex<Option<(String, String)>>,
    pub operations: Mutex<HashMap<String, Value>>,
    pub task_ids: Mutex<HashMap<String, String>>,
    completed_files: Mutex<HashMap<String, String>>,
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

    pub(super) fn poster_owner(&self, session: &str) -> Option<String> {
        let active = self.bind();
        if session.is_empty() || active.session().as_deref() != Some(session) {
            return None;
        }
        active.current_account()
    }

    fn client(&self) -> (String, String) {
        self.engine
            .upgrade()
            .map(|e| super::credentials::guangya_client(&e))
            .unwrap_or_default()
    }

    // Publish the new client identity and retire the old generation under
    // the same lock used for QR acceptance and token refresh. Even if the
    // old token cannot be unlinked its persisted generation no longer fits.
    pub(super) fn replace_client(&self, publish: impl FnOnce()) {
        let mut slot = self.current.lock();
        publish();
        *slot = Some(Account::new(None, self.client()));
        let _ = std::fs::remove_file(&self.file);
    }

    fn bind(&self) -> Bound<'_> {
        let mut slot = self.current.lock();
        let state = slot
            .get_or_insert_with(|| {
                let client = self.client();
                let token = std::fs::read(&self.file)
                    .ok()
                    .and_then(|data| serde_json::from_slice::<Token>(&data).ok())
                    .filter(|t| {
                        t.client_generation == client.1
                            && (!t.access_token.is_empty() || !t.refresh_token.is_empty())
                    });
                Account::new(token, client)
            })
            .clone();
        Bound {
            service: self,
            state,
        }
    }
}

impl Account {
    fn new(token: Option<Token>, client: (String, String)) -> Arc<Self> {
        let owner = token.as_ref().map(|t| {
            let id = if !t.sub.is_empty() {
                &t.sub
            } else if !t.refresh_token.is_empty() {
                &t.refresh_token
            } else {
                &t.access_token
            };
            account_of(id)
        });
        Arc::new(Self {
            session: owner.as_ref().map(|_| random_hex(16)),
            owner,
            client,
            token: Mutex::new(token),
            ..Default::default()
        })
    }
}

struct Bound<'a> {
    service: &'a Guangya,
    state: Arc<Account>,
}

impl std::ops::Deref for Bound<'_> {
    type Target = Account;
    fn deref(&self) -> &Account {
        &self.state
    }
}

impl Bound<'_> {
    fn checked(&self) -> Result<parking_lot::MutexGuard<'_, Option<Arc<Account>>>, Fail> {
        let slot = self.service.current.lock();
        if !slot
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &self.state))
        {
            return Err(Fail::new(
                409,
                "Cloud account changed. Refresh Cloud and confirm again.",
            ));
        }
        Ok(slot)
    }

    fn check(&self) -> Result<(), Fail> {
        self.checked().map(drop)
    }
    fn token(&self) -> Option<Token> {
        self.token.lock().clone()
    }
    fn session(&self) -> Option<String> {
        self.session.clone()
    }
    fn current_account(&self) -> Option<String> {
        self.owner.clone()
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

    fn persist(&self, token: &Token) -> Result<(), Fail> {
        if token.client_generation != self.state.client.1 {
            return Err(Fail::new(409, "The Cloud client changed. Sign in again."));
        }
        let data = serde_json::to_string(token)
            .map_err(|_| Fail::new(500, "Could not encode sign-in."))?;
        crate::paths::write_replacing_private(&self.service.file, &data)
            .map_err(|_| Fail::new(500, "Could not store the Guangyapan sign-in."))
    }

    fn accept_qr(&self, uid: &str, token: Token) -> Result<String, Fail> {
        let mut slot = self.checked()?;
        let mut qr = self.qr.lock();
        if !qr
            .as_ref()
            .is_some_and(|(id, a)| id == uid && a.as_ref().is_some_and(|v| v.expires_at > now_ms()))
        {
            return Err(Fail::new(409, "This sign-in code is no longer active."));
        }
        self.persist(&token)?;
        *qr = None;
        let next = Account::new(Some(token), self.state.client.clone());
        let session = next.session.clone().expect("signed-in account");
        *slot = Some(next);
        Ok(session)
    }

    fn sign_out(&self) -> Result<(), Fail> {
        let mut slot = self.checked()?;
        match std::fs::remove_file(&self.service.file) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(Fail::new(500, "Could not clear the Guangyapan sign-in.")),
        }
        *slot = Some(Account::new(None, self.state.client.clone()));
        Ok(())
    }

    fn refreshed(&self, fresh: Token) -> Result<(), Fail> {
        let _slot = self.checked()?;
        let mut current = self.token.lock();
        let before = current.as_ref().ok_or_else(Fail::signed_out)?;
        if !before.sub.is_empty() && fresh.sub != before.sub {
            return Err(Fail::new(
                409,
                "The refreshed account did not match. Sign in again.",
            ));
        }
        self.persist(&fresh)?;
        *current = Some(fresh);
        Ok(())
    }

    async fn client(&self, url: &str) -> Result<(reqwest::Client, url::Url), Fail> {
        let parsed = url::Url::parse(url).map_err(|e| Fail::new(500, e.to_string()))?;
        let engine = self
            .service
            .engine
            .upgrade()
            .ok_or_else(|| Fail::new(503, "TBot is closing."))?;
        let client = engine
            .net
            .client_no_redirects(&parsed, None)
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
        self.check()?;
        let (client, parsed) = self.client(url).await?;
        self.check()?;
        let reply = transport::post_json(
            &client,
            parsed,
            headers,
            body,
            Duration::from_millis(timeout_ms),
            transport::safe_read(url),
            || self.check(),
        )
        .await?;
        self.check()?;
        Ok(reply)
    }

    fn client_id(&self) -> String {
        self.state.client.0.clone()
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
        if (200..300).contains(&status) && answer.get("error").is_none() {
            if let Some(token) = self.token_from(&answer, None).await {
                self.check()?;
                return Ok(Some(token));
            }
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
        let expires_in = answer["expires_in"]
            .as_i64()
            .unwrap_or(3600)
            .clamp(60, 31_536_000);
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
                self.check().ok()?;
                if let Ok(response) = request.send().await.and_then(|v| v.error_for_status()) {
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
            client_generation: self.state.client.1.clone(),
        })
    }

    async fn access(&self, rejected: Option<&str>) -> Result<String, Fail> {
        self.check()?;
        let token = self.token().ok_or_else(Fail::signed_out)?;
        if rejected != Some(token.access_token.as_str())
            && !token.access_token.is_empty()
            && token.expires_at.saturating_sub(now_ms()) > 60_000
        {
            return Ok(token.access_token);
        }
        let _guard = self.refresh.lock().await;

        self.check()?;
        let latest = self.token().ok_or_else(Fail::signed_out)?;
        if latest.access_token != token.access_token
            && latest.expires_at.saturating_sub(now_ms()) > 60_000
        {
            return Ok(latest.access_token);
        }
        if latest.refresh_token.is_empty() {
            self.sign_out()?;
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
        let fresh = if (200..300).contains(&status) && answer.get("error").is_none() {
            self.token_from(&answer, Some(&latest)).await
        } else {
            None
        };
        match fresh {
            Some(fresh) => {
                let access = fresh.access_token.clone();
                self.refreshed(fresh)?;
                Ok(access)
            }

            None if status == 429 => Err(Fail::new(429, "Guangyapan is busy. Try again later.")),
            None if status == 401 || (status == 400 && answer["error"] == "invalid_grant") => {
                self.sign_out()?;
                Err(Fail::new(401, "Guangyapan sign-in expired. Sign in again."))
            }
            None => Err(Fail::temporary(
                502,
                "Guangyapan could not renew the session. Try again later.",
            )),
        }
    }

    pub async fn call(&self, path: &str, body: Value, timeout_ms: u64) -> Result<Value, Fail> {
        let mut rejected: Option<String> = None;
        loop {
            let access = self.access(rejected.as_deref()).await?;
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
                if rejected.is_some() {
                    let _guard = self.refresh.lock().await;
                    if self.token().is_some_and(|t| t.access_token == access) {
                        self.sign_out()?;
                    }
                    return Err(Fail::new(401, "Guangyapan sign-in expired. Sign in again."));
                }
                rejected = Some(access);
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
            if !(200..300).contains(&status) {
                return Err(Fail::new(
                    502,
                    format!(
                        "Guangyapan answered {status} ({}).",
                        error_text(&answer, status)
                    ),
                ));
            }
            if !answer.is_object() || answer["success"] == false {
                return Err(Fail::temporary(
                    502,
                    "Guangyapan did not confirm this operation.",
                ));
            }
            let code = match answer.get("code") {
                Some(v) => v
                    .as_i64()
                    .or_else(|| v.as_str()?.parse().ok())
                    .ok_or_else(|| {
                        Fail::temporary(502, "Invalid response code from Guangyapan.")
                    })?,
                None if answer.get("data").is_some() || answer["success"] == true => 0,
                None => return Err(Fail::temporary(502, "Incomplete response from Guangyapan.")),
            };
            if code != 0 {
                return Err(Fail::new(502, business_message(code, &answer)));
            }
            return Ok(answer);
        }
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
