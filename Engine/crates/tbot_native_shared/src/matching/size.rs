use super::{
    grammar::{cap, sub},
    text, truthy,
};
use serde_json::Value;
fn number(v: &Value) -> f64 {
    super::super::number(v)
}
fn multiplier(u: &str) -> f64 {
    match u.to_ascii_lowercase().as_str() {
        "tb" | "tib" => 1024_f64.powi(4),
        "gb" | "gib" | "g" => 1024_f64.powi(3),
        "mb" | "mib" => 1024_f64.powi(2),
        "kb" | "kib" => 1024.,
        _ => 1.,
    }
}
fn title_size(v: &Value) -> f64 {
    let s = text(v);
    let Some(c) = cap(
        r"[\[(【]\s*([0-9]+(?:\.[0-9]+)?)\s*(tb|tib|gb|gib|mb|mib|g)\s*[\])】]",
        &s,
        true,
    ) else {
        return 0.;
    };
    let n = c[1].parse::<f64>().unwrap_or(0.);
    if !n.is_finite() || n <= 0. {
        0.
    } else {
        (n * multiplier(&c[2])).round()
    }
}
fn digit_commas(s: &str) -> String {
    let s = sub(r"(?<=[0-9]),(?=[0-9]{3}(?![0-9]))", s, "", false);
    sub(r"(?<=[0-9]),(?=[0-9])", &s, ".", false).replace(',', " ")
}
fn property<'a>(v: &'a Value, a: &str, b: &str) -> &'a Value {
    v.get(a)
        .filter(|v| truthy(v))
        .or_else(|| v.get(b))
        .unwrap_or(&Value::Null)
}
pub fn torrent_size(v: &Value) -> f64 {
    let mut d = number(property(v, "size_bytes", "sizeBytes"));
    if d.is_nan() {
        d = 0.
    }
    if d > 0. && d < 8. * 1024_f64.powi(4) {
        return d;
    }
    let from_title = title_size(v.get("title").unwrap_or(&Value::Null));
    if from_title > 0. && (d <= 0. || d >= 8. * 1024_f64.powi(4)) {
        return from_title;
    }
    if d > 0. {
        return d;
    }
    let s = digit_commas(&text(property(v, "size_text", "sizeText")));
    let Some(c) = cap(r"([0-9.]+)\s*(tb|tib|gb|gib|mb|mib|kb|kib|b)\b", &s, true) else {
        return from_title;
    };
    let p = cap(r"^(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)", &c[1], false)
        .map(|c| c[0].clone())
        .unwrap_or_default();
    let n = p.parse::<f64>().unwrap_or(0.);
    if !n.is_finite() || n <= 0. {
        from_title
    } else {
        (n * multiplier(&c[2])).round()
    }
}
