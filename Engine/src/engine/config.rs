use parking_lot::RwLock;
use std::collections::HashMap;
use std::path::Path;

pub struct Config {
    values: RwLock<HashMap<String, String>>,
}

fn merged_values(
    file_text: &str,
    environment: impl IntoIterator<Item = (String, String)>,
) -> HashMap<String, String> {
    let mut values = HashMap::new();
    for line in file_text.trim_start_matches('\u{feff}').lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let valid = key
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            continue;
        }
        let mut value = value.trim();
        if value.len() >= 2
            && ((value.starts_with('"') && value.ends_with('"'))
                || (value.starts_with('\'') && value.ends_with('\'')))
        {
            value = &value[1..value.len() - 1];
        }
        // Keep the first value from the file, then apply environment overrides.
        values
            .entry(key.to_owned())
            .or_insert_with(|| value.to_owned());
    }
    values.extend(environment);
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
        let values = self.values.read();
        let Some(value) = values.get(key) else {
            return String::new();
        };
        let value = value.trim();
        if value
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case("your-") || s.eq_ignore_ascii_case("your_"))
        {
            return String::new();
        }
        value.to_owned()
    }

    #[cfg(test)]
    pub fn set(&self, key: &str, value: &str) {
        self.values
            .write()
            .insert(key.to_string(), value.to_string());
    }
}

#[test]
fn file_defaults_and_private_overrides() {
    let values = merged_values(
        "\u{feff}A=' first = value '\nA=next\nB=default\n#Ignore=test\n1bad=test\nC=YoUr_Key",
        [("B".to_owned(), "custom".to_owned())],
    );
    assert_eq!(values.len(), 3);
    let config = Config {
        values: RwLock::new(values),
    };
    assert_eq!(config.raw("A").unwrap(), " first = value ");
    assert_eq!(config.secret("A"), "first = value");
    assert_eq!(config.secret("B"), "custom");
    assert!(config.secret("C").is_empty());
}
