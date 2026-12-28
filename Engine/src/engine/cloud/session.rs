use super::cookies::Cookies;
use super::{Cloud, CloudError, Ctx};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};

pub const CHANGED_CODE: &str = "CLOUD_ACCOUNT_CHANGED";

#[derive(Default)]
struct Inner {
    current: Option<String>,
    credential: Option<String>,
}

#[derive(Default)]
pub struct Session {
    inner: Mutex<Inner>,
}

pub fn fingerprint(cookie: &str) -> String {
    hex::encode(Sha256::digest(cookie.as_bytes()))
}

pub fn random_uuid() -> String {
    let mut b: [u8; 16] = rand::random();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

#[derive(Clone, Debug)]
pub struct Auth {
    pub cookies: Cookies,
    pub session: String,
}

impl Auth {
    pub fn ok(&self) -> bool {
        self.cookies.ok
    }
    pub fn header(&self) -> &str {
        &self.cookies.cookie_header
    }
}

impl Cloud {
    pub fn current_session(&self) -> Option<String> {
        self.session.inner.lock().current.clone()
    }

    pub fn is_current_credential(&self, cookie: &str) -> bool {
        self.session.inner.lock().credential.as_deref() == Some(fingerprint(cookie).as_str())
    }

    fn observe_if_current(&self, expected: &Option<String>, cookie: &str) -> Option<String> {
        let next = fingerprint(cookie);
        let mut s = self.session.inner.lock();
        if &s.current != expected {
            return None;
        }
        if s.credential.as_deref() != Some(next.as_str()) {
            self.account_changed();
            s.credential = Some(next);
            s.current = Some(random_uuid());
        }
        Some(s.current.clone().unwrap_or_default())
    }

    pub fn key(&self, ctx: &Ctx, cookie: &str) -> Result<String, CloudError> {
        let s = self.session.inner.lock();
        if s.credential.as_deref() != Some(fingerprint(cookie).as_str()) {
            return Err(CloudError::changed(
                "Cloud account changed. Refresh Cloud before continuing.",
            ));
        }
        if let Some(owner) = &ctx.owner {
            if s.current.as_ref() != Some(owner) {
                return Err(CloudError::changed(
                    "The operation belongs to an earlier cloud session.",
                ));
            }
        }
        Ok(s.current.clone().unwrap_or_default())
    }

    pub fn assert_current(&self, ctx: &Ctx) -> Result<(), CloudError> {
        if let Some(owner) = &ctx.owner {
            if self.session.inner.lock().current.as_ref() != Some(owner) {
                return Err(CloudError::changed("Cloud account changed."));
            }
        }
        Ok(())
    }

    pub async fn read_latest(&self, ctx: &Ctx) -> Result<Auth, CloudError> {
        for _ in 0..3 {
            self.assert_current(ctx)?;
            let before = self.current_session();
            let file = self.setup.cookies_file.clone();
            let result = tokio::task::spawn_blocking(move || super::cookies::read(&file))
                .await
                .map_err(|e| CloudError::plain(e.to_string()))?;
            self.assert_current(ctx)?;

            if result.unreadable {
                return Err(CloudError::status(result.error, 503));
            }

            if before != self.current_session() {
                continue;
            }
            let Some(session) = self
                .observe_if_current(&before, if result.ok { &result.cookie_header } else { "" })
            else {
                continue;
            };
            self.assert_current(ctx)?;
            return Ok(Auth {
                cookies: result,
                session,
            });
        }
        Err(CloudError::changed(
            "Cloud session changed repeatedly. Please retry.",
        ))
    }
}
