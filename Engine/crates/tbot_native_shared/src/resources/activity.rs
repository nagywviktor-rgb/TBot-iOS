use super::super::{arg, js_json_stringify, js_string, js_trim};
use serde_json::{json, Map, Value};
const SOURCES: &[&str] = &[
    "BitSearch API",
    "BitSearch",
    "Knaben",
    "LimeTorrents",
    "Torrent Claw (VIP)",
    "WatchSoMuch",
    "Torrentela",
];
pub fn metadata(v: &Value) -> Map<String, Value> {
    let parsed = if let Some(s) = v.as_str() {
        serde_json::from_str(s).unwrap_or(Value::Null)
    } else {
        v.clone()
    };
    parsed.as_object().cloned().unwrap_or_default()
}
fn count(v: &Value) -> Value {
    if !v.is_string() && !v.is_number() {
        return Value::Null;
    }
    let s = js_trim(&js_string(v)).replace(',', "");
    if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
        return Value::Null;
    }
    s.parse::<u32>().map(|n| json!(n)).unwrap_or(Value::Null)
}
fn observation(v: &Value) -> Value {
    let m = metadata(&v["resource_meta"]);
    let Some(a) = m.get("activity") else {
        return Value::Null;
    };
    let at = a["checkedAt"].as_f64();
    if a["version"] != 1
        || a["method"] != "source"
        || !SOURCES.contains(&a["source"].as_str().unwrap_or(""))
        || count(&a["seeders"]).is_null()
        || count(&a["leechers"]).is_null()
        || !at.is_some_and(|x| x.is_finite() && x > 0.0)
    {
        return Value::Null;
    }
    let mut a = a.as_object().cloned().unwrap_or_default();
    let total = super::super::number(&a["seeders"]) + super::super::number(&a["leechers"]);
    a.insert("total".into(), json!(total));
    Value::Object(a)
}
pub fn merge(first: &Value, next: &Value) -> Value {
    let mut a = metadata(first);
    let b = metadata(next);
    let x = observation(&json!({"resource_meta":a}));
    let y = observation(&json!({"resource_meta":b}));
    let obs = if x.is_null() {
        y
    } else if y.is_null() {
        x
    } else if y["checkedAt"].as_f64() >= x["checkedAt"].as_f64() {
        y
    } else {
        x
    };
    a.extend(b);
    a.shift_remove("activity");
    if !obs.is_null() {
        a.insert("activity".into(), obs);
    }
    if a.is_empty() {
        Value::Null
    } else {
        json!(js_json_stringify(&Value::Object(a)))
    }
}
pub fn dispatch(path: &str, a: &[Value]) -> Option<Result<Value, String>> {
    let k = path.strip_prefix("result-activity.")?;
    Some(Ok(match k {
        "count" => count(arg(a, 0)),
        "sourceObservation" => observation(arg(a, 0)),
        "mergeMeta" => merge(arg(a, 0), arg(a, 1)),
        "sourceMeta" => {
            let s = count(arg(a, 1));
            let l = count(arg(a, 2));
            if !SOURCES.contains(&arg(a, 0).as_str().unwrap_or("")) || s.is_null() || l.is_null() {
                Value::Null
            } else {
                let at = a.get(3).cloned().unwrap_or_else(|| {
                    json!(std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_millis() as u64)
                });
                json!(js_json_stringify(
                    &json!({"activity":{"version":1,"method":"source","source":arg(a,0),"seeders":s,"leechers":l,"total":s.as_u64().unwrap()+l.as_u64().unwrap(),"checkedAt":at}})
                ))
            }
        }
        _ => return None,
    }))
}
