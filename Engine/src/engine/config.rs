use parking_lot::RwLock;
use std::collections::HashMap;
use std::path::Path;

pub struct Config {
    values: RwLock<HashMap<String, String>>,
}

pub fn usable_secret(value: &str) -> String {
    let v = value.trim();
    if v.is_empty() {
        return String::new();
    }
    let lower = v.to_ascii_lowercase();
    if lower.starts_with("your-") || lower.starts_with("your_") {
        return String::new();
    }
    if v.starts_with("YOUR_")
        && v.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return String::new();
    }
    v.to_string()
}

fn parse_dot_env(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw in text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(eq) = line.find('=') else { continue };
        if eq == 0 {
            continue;
        }
        let key = line[..eq].trim();
        let valid = key
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            continue;
        }
        let mut value = line[eq + 1..].trim();
        if value.len() >= 2
            && ((value.starts_with('"') && value.ends_with('"'))
                || (value.starts_with('\'') && value.ends_with('\'')))
        {
            value = &value[1..value.len() - 1];
        }
        out.push((key.to_string(), value.to_string()));
    }
    out
}

pub(crate) fn merged_values(
    file_text: &str,
    environment: impl IntoIterator<Item = (String, String)>,
) -> HashMap<String, String> {
    let mut values = HashMap::new();
    for (key, value) in parse_dot_env(file_text) {
        values.entry(key).or_insert(value);
    }
    for (key, value) in environment {
        values.insert(key, value);
    }
    values
}

impl Config {
    pub fn load(engine_dir: &Path) -> Self {
        let text = std::fs::read_to_string(engine_dir.join(".env")).unwrap_or_default();

        let values = merged_values(
            &text,
            std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
        );
        Config {
            values: RwLock::new(values),
        }
    }

    pub fn raw(&self, key: &str) -> Option<String> {
        self.values.read().get(key).cloned()
    }

    pub fn secret(&self, key: &str) -> String {
        usable_secret(&self.raw(key).unwrap_or_default())
    }

    #[cfg(test)]
    pub fn set(&self, key: &str, value: &str) {
        self.values
            .write()
            .insert(key.to_string(), value.to_string());
    }
}
