use super::jsv;
use super::CloudError;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};

pub fn fail(message: impl Into<String>, status: u16) -> CloudError {
    CloudError::status(message, status)
}

static ID: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(?:0|[1-9][0-9]{0,18})$").expect("id regex"));

pub fn id(value: Option<&Value>, root: bool) -> Result<String, CloudError> {
    if let Some(Value::Number(n)) = value {
        let f = n.as_f64().unwrap_or(f64::NAN);
        if !jsv::is_safe_integer(f) {
            return Err(fail("Invalid cloud ID.", 400));
        }
    }
    let text = jsv::string_or_empty(value);
    if !ID.is_match(&text) || (!root && text == "0") {
        return Err(fail("Invalid cloud ID.", 400));
    }
    Ok(text)
}

pub fn id_str(value: &str, root: bool) -> Result<String, CloudError> {
    id(Some(&Value::String(value.to_string())), root)
}

pub fn count(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    let number = match value {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => {
            s.parse::<f64>().ok()?
        }
        _ => return None,
    };
    (jsv::is_safe_integer(number) && number >= 0.0).then_some(number)
}
fn says_yes(value: &Value) -> bool {
    value == &json!(true) || value.as_f64() == Some(1.0) || value == &json!("1")
}

pub fn successful(body: &Value) -> bool {
    let Some(object) = body.as_object() else {
        return false;
    };
    let mut affirmed = false;
    for key in ["state", "success"] {
        if let Some(value) = object.get(key) {
            if says_yes(value) {
                affirmed = true;
            } else {
                return false;
            }
        }
    }
    for key in ["errno", "errNo", "code"] {
        if let Some(value) = object.get(key) {
            if count(Some(value)) != Some(0.0) {
                return false;
            }
            affirmed = true;
        }
    }
    affirmed
}

pub fn recycle_accepted(body: &Value) -> bool {
    let Some(object) = body.as_object() else {
        return false;
    };
    let blank = |key: &str| match object.get(key) {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty() || s == "0",
        Some(v) => count(Some(v)) == Some(0.0),
    };
    if !["errno", "errNo", "code", "error", "msg", "message"]
        .iter()
        .all(|key| blank(key))
    {
        return false;
    }
    if successful(body) {
        return true;
    }
    let flag = |key: &str| object.get(key).map(says_yes);
    flag("state") == Some(true) && flag("success") != Some(false)
}

pub fn rejection_detail(body: &Value) -> String {
    let text = |key: &str| {
        body.get(key)
            .map(|v| jsv::string_or_empty(Some(v)).trim().to_string())
            .filter(|s| !s.is_empty() && s != "null")
    };
    let message = ["error", "msg", "message", "error_msg"]
        .iter()
        .find_map(|key| text(key));
    let code = ["errno", "errNo", "code"]
        .iter()
        .find_map(|key| text(key))
        .filter(|s| s != "0");
    match (message, code) {
        (Some(m), Some(c)) => format!("{m}, error {c}"),
        (Some(m), None) => m,
        (None, Some(c)) => format!("error {c}"),
        (None, None) => "115 gave no reason".into(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: String,
    pub parent_cid: String,
    pub name: String,
    pub is_folder: bool,
    pub size: f64,
}

impl Item {
    pub fn to_json(&self) -> Value {
        json!({ "id": self.id, "parentCid": self.parent_cid, "name": self.name, "isFolder": self.is_folder, "size": jsv::num(self.size) })
    }
}

fn present(v: Option<&Value>) -> bool {
    !matches!(v, None | Some(Value::Null)) && v != Some(&json!(""))
}

pub fn normalize_item(raw: &Value, parent_cid: &str) -> Result<Item, CloudError> {
    let Some(obj) = raw.as_object() else {
        return Err(fail("Invalid cloud listing entry.", 502));
    };
    let file = present(obj.get("fid"));
    let name = jsv::string_or_empty(obj.get("n"));
    if name.is_empty() {
        return Err(fail("Cloud listing entry has no name.", 502));
    }
    let parent = id_str(parent_cid, true)?;
    let declared = if file { obj.get("cid") } else { obj.get("pid") };
    if !matches!(declared, None | Some(Value::Null)) && id(declared, true)? != parent {
        return Err(fail(
            "Cloud item belongs to a different parent. Refresh Cloud.",
            409,
        ));
    }
    let size = jsv::number(obj.get("s"));
    Ok(Item {
        id: id(if file { obj.get("fid") } else { obj.get("cid") }, false)?,
        parent_cid: parent,
        name,
        is_folder: !file,
        size: if file && size.is_finite() {
            size.max(0.0)
        } else {
            0.0
        },
    })
}

pub fn listing_page(body: &Value, parent_cid: &str) -> Result<(Vec<Value>, f64), CloudError> {
    let rows = body.get("data").and_then(Value::as_array);
    if !successful(body) || rows.is_none() {
        return Err(fail("115 did not return a successful folder listing.", 502));
    }
    let total = count(body.get("count"))
        .ok_or_else(|| fail("Missing or invalid cloud listing count.", 502))?;
    let rows = rows.cloned().unwrap_or_default();
    for row in &rows {
        normalize_item(row, parent_cid)?;
    }
    Ok((rows, total))
}

pub fn verify_recycle_ids(
    items: &[Value],
    parent_cid: &str,
    ids: &[Value],
    protected: &[String],
) -> Result<Vec<String>, CloudError> {
    let parent = id_str(parent_cid, true)?;
    if ids.is_empty() {
        return Err(fail("Select at least one cloud item.", 400));
    }
    let mut requested: Vec<String> = Vec::new();
    for value in ids {
        let v = id(Some(value), false)?;
        if !requested.contains(&v) {
            requested.push(v);
        }
    }
    let mut protected_set: Vec<String> = vec!["0".into(), parent.clone()];
    protected_set.extend(protected.iter().cloned());
    if requested.iter().any(|v| protected_set.contains(v)) {
        return Err(fail(
            "Refusing to recycle a protected folder or parent.",
            400,
        ));
    }
    let rows = items
        .iter()
        .map(|item| normalize_item(item, &parent))
        .collect::<Result<Vec<_>, _>>()?;
    for value in &requested {
        if rows.iter().filter(|row| &row.id == value).count() != 1 {
            return Err(fail(
                "The selected cloud item is no longer in its expected folder.",
                409,
            ));
        }
    }
    Ok(requested)
}
