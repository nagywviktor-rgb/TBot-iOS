use super::CloudError;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::Value;

pub type Clock = Box<dyn Fn() -> i64 + Send + Sync>;

pub fn system_now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[derive(Default)]
struct State {
    until: i64,
    strikes: u32,
    last_block: i64,
}

pub struct Gate {
    state: Mutex<State>,
    now: Clock,
}

pub const COOLDOWN_CODE: &str = "ERR_115_COOLDOWN";
const MAX_RETRY_AFTER_MS: i64 = 60 * 60 * 1000;

pub fn is_115_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    ["115.com", "115cdn.com"]
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

static BLOCK_TEXT: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)rate.?limit|too many requests|频繁|频率|请求过多").expect("block regex")
});
static NUMERIC: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[0-9]+(\.[0-9]+)?$").expect("numeric regex"));

pub fn is_block(status: u16, body: &Value) -> bool {
    if status == 405 || status == 429 {
        return true;
    }
    let Some(obj) = body.as_object() else {
        return false;
    };
    let state = obj.get("state");
    let failed = matches!(state, Some(Value::Bool(false)))
        || state
            .map(|s| s.is_number() && s.as_f64() == Some(0.0))
            .unwrap_or(false)
        || state == Some(&Value::String("0".into()));
    if !failed {
        return false;
    }
    let text =
        super::jsv::first_truthy(&[obj.get("error"), obj.get("error_msg"), obj.get("message")]);
    BLOCK_TEXT.is_match(&super::jsv::string_or_empty(text))
}

impl Gate {
    pub fn new(now: Clock) -> Self {
        Gate {
            state: Mutex::new(State::default()),
            now,
        }
    }

    pub fn remaining_ms(&self) -> i64 {
        (self.state.lock().until - (self.now)()).max(0)
    }

    pub fn error(&self) -> CloudError {
        let seconds = ((self.remaining_ms() as f64) / 1000.0).ceil().max(1.0) as i64;
        let minutes = ((seconds as f64) / 60.0).ceil() as i64;
        let message = format!(
            "115 requests are paused after a rate limit. Try again in {minutes} minute(s)."
        );
        CloudError {
            message,
            code: Some(COOLDOWN_CODE),
            response: Some(429),
            retry_after: Some(seconds.to_string()),
            ..Default::default()
        }
    }

    pub fn block(&self, retry_after: Option<&str>) {
        let timestamp = (self.now)();
        let mut s = self.state.lock();

        if timestamp >= s.until {
            if timestamp - s.last_block > 60 * 60 * 1000 {
                s.strikes = 0;
            }
            s.strikes += 1;
            s.last_block = timestamp;
            let minutes = (5i64 * 2i64.pow((s.strikes - 1).min(3))).min(30);
            s.until = timestamp + minutes * 60_000;
        }
        if let Some(value) = retry_after {
            let requested = if NUMERIC.is_match(value) {
                value
                    .parse::<f64>()
                    .ok()
                    .map(|secs| timestamp.saturating_add((secs * 1000.0) as i64))
            } else {
                chrono::DateTime::parse_from_rfc2822(value.trim())
                    .or_else(|_| chrono::DateTime::parse_from_rfc3339(value.trim()))
                    .ok()
                    .map(|d| d.timestamp_millis())
            };
            if let Some(requested) = requested {
                s.until = s
                    .until
                    .max(requested.min(timestamp.saturating_add(MAX_RETRY_AFTER_MS)));
            }
        }
    }
}
