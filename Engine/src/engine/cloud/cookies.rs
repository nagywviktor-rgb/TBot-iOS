use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{Map, Value};
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Cookies {
    pub ok: bool,
    pub cookie_header: String,
    pub cookies: Map<String, Value>,
    pub error: String,
    pub unreadable: bool,
}

impl Cookies {
    fn failed(error: &str) -> Self {
        Cookies {
            ok: false,
            cookie_header: String::new(),
            cookies: Map::new(),
            error: error.into(),
            unreadable: false,
        }
    }
}

pub fn header(cookies: &Map<String, Value>) -> String {
    cookies
        .iter()
        .map(|(k, v)| format!("{k}={}", super::jsv::string(Some(v))))
        .collect::<Vec<_>>()
        .join("; ")
}

pub fn read(file: &Path) -> Cookies {
    if file.exists() {
        match std::fs::read_to_string(file)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string()))
        {
            Ok(Value::Object(cookies)) => {
                if let Ok(cookies) = validate(&cookies) {
                    return Cookies {
                        ok: true,
                        cookie_header: header(&cookies),
                        cookies,
                        error: String::new(),
                        unreadable: false,
                    };
                }
            }
            Ok(_) => {}
            Err(error) => {
                crate::log::log(format!("Failed to read 115cookies.json: {error}"));
                return Cookies {
                    unreadable: true,
                    ..Cookies::failed(
                        "The 115 sign-in file could not be read just now. Try again in a moment.",
                    )
                };
            }
        }
    }
    Cookies::failed("Sign in to 115 with the QR code in this app.")
}

static KEY: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[a-zA-Z0-9_-]+$").expect("cookie key regex"));

fn clean_value(v: &str) -> bool {
    !v.contains([';', '\r', '\n', '\0'])
}

pub fn validate(cookies: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    for key in ["UID", "CID", "SEID"] {
        match cookies.get(key) {
            Some(Value::String(v)) if !v.is_empty() && clean_value(v) => {}
            _ => return Err("115 approved the QR code but did not provide a complete authenticated session. Request a new code.".into()),
        }
    }
    let mut clean = Map::new();
    for (key, value) in cookies {
        if let Value::String(v) = value {
            if KEY.is_match(key) && clean_value(v) {
                clean.insert(key.clone(), value.clone());
            }
        }
    }
    Ok(clean)
}

pub fn write(cookies: &Map<String, Value>, file: &Path) -> Result<(), String> {
    let clean = validate(cookies)?;
    let text = serde_json::to_string_pretty(&Value::Object(clean)).map_err(|e| e.to_string())?;
    crate::paths::write_replacing_private(file, &text).map_err(|e| e.to_string())
}
