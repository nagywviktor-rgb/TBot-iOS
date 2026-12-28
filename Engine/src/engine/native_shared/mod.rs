use serde_json::{json, Value};
pub mod catalogue;
pub mod matching;
pub mod resources;
pub mod statistics;
pub mod titles;
pub fn dispatch(path: &str, args: &[Value]) -> Option<Result<Value, String>> {
    catalogue_dispatch(path)
        .or_else(|| statistics::dispatch(path, args))
        .or_else(|| resources::dispatch(path, args))
        .or_else(|| titles::dispatch(path, args))
        .or_else(|| matching::dispatch(path, args))
        .map(|r| {
            r.map(|mut v| {
                canonicalize_json_numbers(&mut v);
                v
            })
        })
}
fn catalogue_dispatch(path: &str) -> Option<Result<Value, String>> {
    use catalogue::{names, LIVE, LOCAL};
    let (module, key) = path.split_once('.')?;
    if module != "source-catalog" && module != "source-averages" {
        return None;
    }
    Some(Ok(match key {
        "SOURCE_NAMES" => json!(names()),
        "LIVE_SOURCES" if module == "source-catalog" => json!(LIVE),
        "LOCAL_SOURCES" if module == "source-catalog" => json!(LOCAL),
        "FILMPARSER_SOURCE" if module == "source-catalog" => json!(LIVE.last().unwrap()),
        "ADDITIONAL_SOURCES" => json!(&LIVE[LIVE.len() - 3..]),
        "EXTENDED_SOURCE_TIMEOUT_MS" if module == "source-catalog" => json!(1800000),
        "EXTENDED_SEARCH_TIMEOUT_MS" => json!(1920000),
        "WINDOW" if module == "source-averages" => json!(statistics::HUNT_WINDOW),
        _ => return None,
    }))
}
pub(crate) fn arg(args: &[Value], n: usize) -> &Value {
    args.get(n).unwrap_or(&Value::Null)
}
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}
pub(crate) fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::String(s) => s.clone(),
        Value::Number(n) => number_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() {
                    String::new()
                } else {
                    js_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
        _ => v.to_string(),
    }
}
pub(crate) fn string_or_empty(v: &Value) -> String {
    if truthy(v) {
        js_string(v)
    } else {
        String::new()
    }
}
pub(crate) fn js_whitespace(c: char) -> bool {
    matches!(c,'\u{0009}'..='\u{000d}'|'\u{0020}'|'\u{00a0}'|'\u{1680}'|'\u{2000}'..='\u{200a}'|'\u{2028}'|'\u{2029}'|'\u{202f}'|'\u{205f}'|'\u{3000}'|'\u{feff}')
}
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(js_whitespace)
}
pub(crate) fn number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::Object(_) => f64::NAN,
        _ => {
            let text = js_string(v);
            let s = js_trim(&text);
            if s.is_empty() {
                return 0.0;
            }
            for (prefix, radix) in [
                ("0x", 16),
                ("0X", 16),
                ("0b", 2),
                ("0B", 2),
                ("0o", 8),
                ("0O", 8),
            ] {
                if let Some(d) = s.strip_prefix(prefix) {
                    if d.is_empty() {
                        return f64::NAN;
                    }
                    let mut n = 0.0;
                    for c in d.chars() {
                        let Some(d) = c.to_digit(radix) else {
                            return f64::NAN;
                        };
                        n = n * radix as f64 + d as f64
                    }
                    return n;
                }
            }
            if !cached_regex(
                r"^[+-]?(?:Infinity|(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?)$",
            )
            .is_match(s)
            {
                return f64::NAN;
            }
            s.parse().unwrap_or(f64::NAN)
        }
    }
}
pub(crate) fn number_string(n: f64) -> String {
    if n == 0.0 {
        return "0".into();
    }
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if n.abs() >= 1e21 || n.abs() < 1e-6 {
        let s = format!("{n:e}");
        let (a, b) = s.split_once('e').unwrap();
        return format!("{a}e{}{b}", if b.starts_with('-') { "" } else { "+" });
    }
    n.to_string()
}
pub(crate) fn cached_regex(pattern: &str) -> std::sync::Arc<regex::Regex> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<regex::Regex>>>,
    > = std::sync::OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    if let Some(regex) = cache.get(pattern) {
        return regex.clone();
    }
    let regex = std::sync::Arc::new(regex::Regex::new(pattern).expect("native helper regex"));
    cache.insert(pattern.to_owned(), regex.clone());
    regex
}
pub(crate) fn js_json_stringify(v: &Value) -> String {
    match v {
        Value::Number(n) => number_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::Array(a) => format!(
            "[{}]",
            a.iter()
                .map(js_json_stringify)
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Object(m) => {
            let mut keys = m.keys().collect::<Vec<_>>();
            let index = |s: &str| {
                s.parse::<u32>()
                    .ok()
                    .filter(|n| *n < u32::MAX && n.to_string() == s)
            };
            keys.sort_by(|a, b| match (index(a), index(b)) {
                (Some(a), Some(b)) => a.cmp(&b),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                _ => std::cmp::Ordering::Equal,
            });
            format!(
                "{{{}}}",
                keys.into_iter()
                    .map(|k| format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap(),
                        js_json_stringify(&m[k])
                    ))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        _ => v.to_string(),
    }
}
pub(crate) fn canonicalize_json_numbers(v: &mut Value) {
    match v {
        Value::Number(n) if n.as_i64().is_some_and(|i| i.unsigned_abs() < (1u64 << 53)) => {}
        Value::Number(n) => {
            *v = serde_json::from_str(&number_string(
                n.as_f64().expect("JSON number fits binary64"),
            ))
            .expect("finite JS number JSON")
        }
        Value::Array(a) => a.iter_mut().for_each(canonicalize_json_numbers),
        Value::Object(m) => m.values_mut().for_each(canonicalize_json_numbers),
        _ => {}
    }
}
