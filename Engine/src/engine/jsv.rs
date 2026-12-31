use serde_json::Value;

use crate::engine::native_shared;
pub use crate::engine::native_shared::{js_trim as trim, number_string as number_text};

pub fn truthy(value: Option<&Value>) -> bool {
    value.is_some_and(native_shared::truthy)
}

pub fn or<'a>(values: &[Option<&'a Value>]) -> Option<&'a Value> {
    for value in values {
        if truthy(*value) {
            return *value;
        }
    }
    values.last().copied().flatten()
}

pub fn nullish<'a>(values: &[Option<&'a Value>]) -> Option<&'a Value> {
    for value in values {
        if !matches!(value, None | Some(Value::Null)) {
            return *value;
        }
    }
    None
}

pub fn string(value: Option<&Value>) -> String {
    value.map_or_else(|| "undefined".into(), native_shared::js_string)
}

pub fn string_or(values: &[Option<&Value>]) -> String {
    match or(values) {
        Some(value) if truthy(Some(value)) => string(Some(value)),
        _ => String::new(),
    }
}

pub fn number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => number_from_str(s),
        Some(Value::Array(items)) => match items.len() {
            0 => 0.0,

            1 => match &items[0] {
                Value::Null => 0.0,
                item => number_from_str(&string(Some(item))),
            },
            _ => f64::NAN,
        },
        Some(Value::Object(_)) => f64::NAN,
    }
}

pub fn number_from_str(text: &str) -> f64 {
    let text = trim(text);
    if text.is_empty() {
        return 0.0;
    }
    let radix = |prefix: &str, radix: u32| {
        text.strip_prefix(prefix)
            .or_else(|| text.strip_prefix(&prefix.to_ascii_uppercase()))
            .map(|digits| {
                if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                    f64::NAN
                } else {
                    u128::from_str_radix(digits, radix)
                        .map(|n| n as f64)
                        .unwrap_or(f64::NAN)
                }
            })
    };
    if let Some(n) = radix("0x", 16)
        .or_else(|| radix("0o", 8))
        .or_else(|| radix("0b", 2))
    {
        return n;
    }
    let unsigned = text.trim_start_matches(['+', '-']);
    if unsigned == "Infinity" && text.len() - unsigned.len() <= 1 {
        return if text.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }

    if !unsigned
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'))
    {
        return f64::NAN;
    }
    text.parse::<f64>().unwrap_or(f64::NAN)
}

pub fn is_safe_integer(value: f64) -> bool {
    value.is_finite() && value == value.trunc() && value.abs() <= 9_007_199_254_740_991.0
}

pub fn num(value: f64) -> Value {
    if !value.is_finite() {
        return Value::Null;
    }
    if is_safe_integer(value) {
        return Value::from(value as i64);
    }
    serde_json::Number::from_f64(value)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

pub fn len16(text: &str) -> usize {
    text.encode_utf16().count()
}

pub fn slice16(text: &str, n: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in text.chars() {
        used += c.len_utf16();
        if used > n {
            break;
        }
        out.push(c);
    }
    out
}

#[test]
fn cloud_ids_and_search_string_conventions_are_distinct() {
    use crate::engine::{cloud::jsv as cloud, search::util};
    use serde_json::json;
    let id = json!(u64::MAX);
    let row = json!([id, null, [false, {}, "片"], 0.0000001]);
    assert_eq!(
        cloud::string(Some(&row)),
        "18446744073709551615,,false,[object Object],片,1e-7"
    );
    assert_eq!(
        string(Some(&row)),
        "18446744073709552000,,false,[object Object],片,1e-7"
    );
    assert_eq!(
        util::js_string(Some(&row)),
        "18446744073709551616,,false,[object Object],片,0.0000001"
    );
    assert_eq!(string(None), "undefined");
    assert_eq!(util::js_string(None), "");
    assert_eq!(cloud::string_or_empty(Some(&Value::Null)), "");
    assert_eq!(number_text(1e-6), "0.000001");
    assert_eq!(number_text(1e21), "1e+21");
}
