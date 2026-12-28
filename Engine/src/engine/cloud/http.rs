use super::cooldown::is_115_host;
use super::{Abort, Cloud, CloudError, Ctx};
use http::Method;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

pub const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";

pub struct Req {
    pub method: Method,
    pub url: String,
    pub query: Vec<(String, String)>,
    pub form: Option<String>,
    pub headers: Vec<(String, String)>,
    pub timeout_ms: u64,
    pub dispatched: Option<Arc<AtomicBool>>,
}

impl Req {
    pub fn get(url: &str, timeout_ms: u64) -> Self {
        Req {
            method: Method::GET,
            url: url.into(),
            query: vec![],
            form: None,
            headers: vec![],
            timeout_ms,
            dispatched: None,
        }
    }
    pub fn post(url: &str, form: String, timeout_ms: u64) -> Self {
        Req {
            method: Method::POST,
            url: url.into(),
            query: vec![],
            form: Some(form),
            headers: vec![],
            timeout_ms,
            dispatched: None,
        }
    }
    pub fn track_dispatch(mut self, flag: Arc<AtomicBool>) -> Self {
        self.dispatched = Some(flag);
        self
    }
    pub fn query(mut self, pairs: &[(&str, String)]) -> Self {
        self.query
            .extend(pairs.iter().map(|(k, v)| (k.to_string(), v.clone())));
        self
    }
    pub fn headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.headers = headers;
        self
    }
    fn cookie(&self) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    }
}

pub struct Resp {
    pub data: Value,
    pub set_cookie: Vec<String>,
}

impl Resp {
    pub fn body_or_empty(self) -> Value {
        if super::jsv::truthy(Some(&self.data)) {
            self.data
        } else {
            Value::Object(Default::default())
        }
    }
}

pub fn form(pairs: &[(&str, String)]) -> String {
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        s.append_pair(k, v);
    }
    s.finish()
}

fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
}

fn is_115_com(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    h == "115.com" || h.ends_with(".115.com")
}

enum Binding {
    Unbound,
    Owned(String),
    Current(String),
}

impl Cloud {
    fn physical_url(
        &self,
        logical: &str,
        query: &[(String, String)],
    ) -> Result<url::Url, CloudError> {
        let mut url = url::Url::parse(logical).map_err(|e| CloudError::plain(e.to_string()))?;
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
        }
        if let Some(base) = &self.setup.base {
            let rewritten = format!(
                "{}/{}{}{}",
                base.trim_end_matches('/'),
                url.host_str().unwrap_or(""),
                url.path(),
                url.query().map(|q| format!("?{q}")).unwrap_or_default()
            );
            url = url::Url::parse(&rewritten).map_err(|e| CloudError::plain(e.to_string()))?;
        }
        Ok(url)
    }

    pub async fn send(&self, ctx: &Ctx, req: Req) -> Result<Resp, CloudError> {
        self.send_inner(ctx, req, None).await
    }

    pub async fn send_unless_aborted(
        &self,
        ctx: &Ctx,
        req: Req,
        abort: &Abort,
    ) -> Result<Resp, CloudError> {
        self.send_inner(ctx, req, Some(abort)).await
    }

    fn bind(&self, ctx: &Ctx, host: &str, cookie: Option<&str>) -> Binding {
        if !is_115_com(host) {
            return Binding::Unbound;
        }
        if let Some(owner) = &ctx.owner {
            return Binding::Owned(owner.clone());
        }
        match cookie
            .filter(|c| self.is_current_credential(c))
            .and_then(|_| self.current_session())
        {
            Some(session) => Binding::Current(session),
            None => Binding::Unbound,
        }
    }

    fn guard(&self, ctx: &Ctx, binding: &Binding, cookie: Option<&str>) -> Result<(), CloudError> {
        let session = match binding {
            Binding::Unbound => return Ok(()),
            Binding::Owned(session) => {
                self.assert_current(ctx)?;
                session
            }
            Binding::Current(session) => session,
        };
        if self.current_session().as_ref() != Some(session) {
            return Err(CloudError::changed("Cloud account changed."));
        }
        if let Some(cookie) = cookie {
            self.key(ctx, cookie)?;
        }
        Ok(())
    }

    async fn send_inner(
        &self,
        ctx: &Ctx,
        req: Req,
        abort: Option<&Abort>,
    ) -> Result<Resp, CloudError> {
        if let Some(abort) = abort {
            abort.check()?;
        }
        let host = host_of(&req.url).unwrap_or_default();

        let binding = self.bind(ctx, &host, req.cookie());
        self.guard(ctx, &binding, req.cookie())?;

        let gated = is_115_host(&host);
        if gated && self.gate.remaining_ms() > 0 {
            return Err(self.gate.error());
        }
        let result = self.transport(ctx, &binding, &req, abort).await;

        let result = match result {
            Ok((status, data, set_cookie, retry_after)) => {
                if gated && super::cooldown::is_block(status, &data) {
                    self.gate.block(retry_after.as_deref());
                    Err(self.gate.error())
                } else if !(200..300).contains(&status) {
                    Err(CloudError {
                        message: format!("Request failed with status code {status}"),
                        response: Some(status),
                        ..Default::default()
                    })
                } else {
                    Ok(Resp { data, set_cookie })
                }
            }
            Err(e) => Err(e),
        };

        self.guard(ctx, &binding, req.cookie())?;
        result
    }

    async fn transport(
        &self,
        ctx: &Ctx,
        binding: &Binding,
        req: &Req,
        abort: Option<&Abort>,
    ) -> Result<(u16, Value, Vec<String>, Option<String>), CloudError> {
        let url = self.physical_url(&req.url, &req.query)?;
        let client = (self.setup.client_for)(url.clone())
            .await
            .map_err(CloudError::plain)?;
        if let Some(abort) = abort {
            abort.check()?;
        }

        self.guard(ctx, binding, req.cookie())?;
        let host = host_of(&req.url).unwrap_or_default();
        if is_115_host(&host) && self.gate.remaining_ms() > 0 {
            return Err(self.gate.error());
        }
        let mut builder = client
            .request(req.method.clone(), url)
            .timeout(Duration::from_millis(req.timeout_ms));
        for (k, v) in &req.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        if let Some(form) = &req.form {
            if !req
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            {
                builder = builder.header("Content-Type", "application/x-www-form-urlencoded");
            }
            builder = builder.body(form.clone());
        }
        if let Some(abort) = abort {
            abort.check()?;
        }
        if let Some(flag) = &req.dispatched {
            flag.store(true, Ordering::SeqCst);
        }
        let response = builder
            .send()
            .await
            .map_err(|e| transport_error(&e, req.timeout_ms))?;
        let status = response.status().as_u16();
        let set_cookie = response
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok().map(str::to_string))
            .collect();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = read_capped(response, MAX_RESPONSE_BYTES, req.timeout_ms).await?;

        let text = String::from_utf8_lossy(&bytes);
        let data = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'))
            .unwrap_or_else(|_| Value::String(text.into_owned()));
        Ok((status, data, set_cookie, retry_after))
    }
}

pub(super) async fn read_capped(
    mut response: reqwest::Response,
    max: usize,
    timeout_ms: u64,
) -> Result<Vec<u8>, CloudError> {
    if response.content_length().is_some_and(|n| n > max as u64) {
        return Err(CloudError::status(
            "115 response exceeded the allowed size.",
            502,
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| transport_error(&e, timeout_ms))?
    {
        append_capped(&mut bytes, &chunk, max)?;
    }
    Ok(bytes)
}

fn append_capped(out: &mut Vec<u8>, chunk: &[u8], max: usize) -> Result<(), CloudError> {
    if chunk.len() > max.saturating_sub(out.len()) {
        return Err(CloudError::status(
            "115 response exceeded the allowed size.",
            502,
        ));
    }
    out.extend_from_slice(chunk);
    Ok(())
}

fn transport_error(e: &reqwest::Error, timeout_ms: u64) -> CloudError {
    if e.is_timeout() {
        CloudError {
            message: format!("timeout of {timeout_ms}ms exceeded"),
            code: Some("ECONNABORTED"),
            ..Default::default()
        }
    } else {
        CloudError::plain(error_text(e))
    }
}

fn error_text(e: &reqwest::Error) -> String {
    use std::error::Error;
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        text = s.to_string();
        source = s.source();
    }
    text
}
