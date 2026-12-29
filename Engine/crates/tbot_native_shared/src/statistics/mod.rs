use super::{arg, catalogue, js_string, number, string_or_empty, truthy};
use serde_json::{json, Map, Value};
pub(crate) const HUNT_WINDOW: usize = 100;
fn unique(v: &Value) -> f64 {
    let n = number(v);
    if n.is_finite() && n > 0.0 {
        n
    } else {
        0.0
    }
}
fn elapsed(v: &Value) -> Value {
    let n = number(v);
    if n.is_finite() && n > 0.0 {
        json!(n)
    } else {
        Value::Null
    }
}
fn fallback(v: &Value, d: Value) -> Value {
    if truthy(v) {
        v.clone()
    } else {
        d
    }
}
fn compact(a: &[Value]) -> Value {
    json!({"id":string_or_empty(arg(a,0)),"at":fallback(arg(a,1),Value::Null),"sources":fallback(arg(a,2),json!({}))})
}
fn averages(hunts: &Value, names: &Value) -> Result<Value, String> {
    let defaults = json!(catalogue::names());
    let names = if truthy(names) { names } else { &defaults };
    let names = names.as_array().ok_or("TypeError: list is not iterable")?;
    let empty = Vec::new();
    let hunts = if truthy(hunts) {
        hunts.as_array().ok_or("TypeError: not iterable")?
    } else {
        &empty
    };
    let mut out = Map::new();
    for name in names {
        let key = js_string(name);
        let (mut us, mut un, mut fs, mut fnn) = (0.0, 0, 0.0, 0);
        for h in hunts {
            let s = &h["sources"][&key];
            if !truthy(s) {
                continue;
            }
            us += unique(&s["unique"]);
            un += 1;
            if let Some(n) = elapsed(&s["elapsedSeconds"]).as_f64() {
                fs += n;
                fnn += 1
            }
        }
        out.insert(key,json!({"avgUnique":if un>0{json!(us/un as f64)}else{Value::Null},"avgFetchSeconds":if fnn>0{json!(fs/fnn as f64)}else{Value::Null},"samples":un,"fetchSamples":fnn}));
    }
    Ok(Value::Object(out))
}
pub fn dispatch(path: &str, a: &[Value]) -> Option<Result<Value, String>> {
    let key = path.strip_prefix("source-averages.")?;
    let x = arg(a, 0);
    Some(match key {
        "snapshotFromHuntSources" | "snapshotFromHistorySources" => {
            let mut out = Map::new();
            if let Some(m) = x.as_object() {
                for (n, s) in m {
                    if !catalogue::names().contains(&n.as_str()) || !truthy(s) {
                        continue;
                    }
                    let u =
                        if key == "snapshotFromHistorySources" && !s["uniqueHashCount"].is_null() {
                            &s["uniqueHashCount"]
                        } else {
                            &s["unique"]
                        };
                    out.insert(n.clone(),json!({"unique":unique(u),"elapsedSeconds":if key=="snapshotFromHuntSources"&&truthy(&s["local"]){Value::Null}else{elapsed(&s["elapsedSeconds"])}}));
                }
            }
            Ok(Value::Object(out))
        }
        "compactHuntRecord" => Ok(compact(a)),
        "pushHunt" => {
            let h = arg(a, 1);
            let id = string_or_empty(&h["id"]);
            let mut list = x.as_array().cloned().unwrap_or_default();
            if !id.is_empty() {
                list.retain(|r| js_string(&r["id"]) != id)
            }
            list.push(compact(&[json!(id), h["at"].clone(), h["sources"].clone()]));
            if list.len() > HUNT_WINDOW {
                list.drain(0..list.len() - HUNT_WINDOW);
            }
            Ok(json!(list))
        }
        "overlayHunt" => {
            let h = arg(a, 1);
            if !truthy(&h["id"]) {
                Ok(x.clone())
            } else if let Some(list) = x.as_array() {
                let id = js_string(&h["id"]);
                Ok(Value::Array(list.iter().map(|r|{if js_string(&r["id"])!=id{return r.clone()}let mut s=r["sources"].as_object().cloned().unwrap_or_default();if let Some(m)=h["sources"].as_object(){s.extend(m.clone())}json!({"id":r["id"],"at":fallback(&h["at"],r["at"].clone()),"sources":s})}).collect()))
            } else if !truthy(x) {
                Ok(json!([]))
            } else {
                Err("TypeError: not a function".into())
            }
        }
        "averagesFromHunts" => averages(x, arg(a, 1)),
        "payloadFromHunts" => averages(x, &Value::Null).map(
            |s| json!({"window":HUNT_WINDOW,"hunts":x.as_array().map_or(0,|v|v.len()),"sources":s}),
        ),
        _ => return None,
    })
}
