use super::{grammar::*, js_string, size};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Offset, TimeZone, Utc};
use serde_json::Value;
fn epoch_local(d: NaiveDateTime) -> f64 {
    epoch_in(&chrono::Local, d)
}
pub(super) fn epoch_in<Tz: TimeZone>(tz: &Tz, d: NaiveDateTime) -> f64 {
    let mut offsets = Vec::new();
    for h in [-48, -24, -12, 0, 12, 24, 48] {
        if let Some(probe) = d.checked_add_signed(chrono::Duration::hours(h)) {
            let o = tz.offset_from_utc_datetime(&probe).fix().local_minus_utc();
            if !offsets.contains(&o) {
                offsets.push(o)
            }
        }
    }
    let mut exact = Vec::new();
    let mut after = Vec::new();
    for o in offsets {
        let Some(utc) = d.checked_sub_signed(chrono::Duration::seconds(o as i64)) else {
            continue;
        };
        let resolved = tz.from_utc_datetime(&utc).naive_local();
        let t = Utc.from_utc_datetime(&utc).timestamp_millis();
        if resolved == d {
            exact.push(t)
        } else if resolved > d {
            after.push(((resolved - d).num_milliseconds(), t))
        }
    }
    if let Some(t) = exact.into_iter().min() {
        return t as f64;
    }
    after.sort();
    after.first().map(|(_, t)| *t as f64).unwrap_or(0.)
}

#[allow(clippy::too_many_arguments)]
fn stamp(
    y: i32,
    m: u32,
    d: u32,
    h: u32,
    min: u32,
    sec: u32,
    ms: u32,
    zone: Option<i32>,
) -> Option<f64> {
    if !(1..=12).contains(&m)
        || !(1..=31).contains(&d)
        || h > 24
        || min > 59
        || sec > 59
        || (h == 24 && (min != 0 || sec != 0 || ms != 0))
    {
        return None;
    }
    let base = NaiveDate::from_ymd_opt(y, m, 1)?
        .and_hms_milli_opt(0, min, sec, ms)?
        .checked_add_signed(
            chrono::Duration::days((d - 1) as i64) + chrono::Duration::hours(h as i64),
        )?;
    Some(match zone {
        Some(z) => Utc.from_utc_datetime(&base).timestamp_millis() as f64 - z as f64 * 60000.,
        None => epoch_local(base),
    })
}
pub fn date(v: &Value) -> f64 {
    let original = js_string(v);
    let s = super::trim(&original);
    if s.is_empty() {
        return 0.;
    }
    if let Some(c) = cap(
        r"^([+-]\d{6}|\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2})(?:\.(\d+))?)?(Z|[+-]\d{2}:?\d{2})?$",
        s,
        false,
    ) {
        let n = |i: usize| c[i].parse::<u32>().unwrap_or(0);
        let zone = if c[8] == "Z" {
            Some(0)
        } else if !c[8].is_empty() {
            let z = c[8].replace(':', "");
            let h = z[1..3].parse::<i32>().unwrap();
            let m = z[3..5].parse::<i32>().unwrap();
            if h > 23 || m > 59 {
                return 0.;
            }
            Some((h * 60 + m) * if z.starts_with('-') { -1 } else { 1 })
        } else {
            None
        };
        let ms = format!("{}000", c[7]);
        return stamp(
            c[1].parse().unwrap_or(0),
            n(2),
            n(3),
            n(4),
            n(5),
            n(6),
            ms[..3].parse().unwrap_or(0),
            zone,
        )
        .unwrap_or(0.);
    }
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return d.timestamp_millis() as f64;
    }
    if let Ok(d) = DateTime::parse_from_rfc2822(s) {
        return d.timestamp_millis() as f64;
    }
    if let Some(c) = cap(r"^([+-]?\d{4,6})(?:-(\d{1,2})(?:-(\d{1,2}))?)?$", s, false) {
        let iso = original == s && test(r"^(?:\d{4}|[+-]\d{6})(?:-\d{2}(?:-\d{2})?)?$", s, false);
        return stamp(
            c[1].parse().unwrap_or(0),
            c[2].parse().unwrap_or(1),
            c[3].parse().unwrap_or(1),
            0,
            0,
            0,
            0,
            if iso { Some(0) } else { None },
        )
        .unwrap_or(0.);
    }
    let stripped = sub(r"\s*\([^)]*\)\s*$", s, "", false);
    for f in ["%a %b %d %Y %H:%M:%S GMT%z", "%a %b %d %Y %H:%M:%S %z"] {
        if let Ok(d) = DateTime::parse_from_str(&stripped, f) {
            return d.timestamp_millis() as f64;
        }
    }
    for f in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M",
        "%Y/%m/%d %H:%M:%S",
    ] {
        if let Ok(d) = NaiveDateTime::parse_from_str(s, f) {
            return epoch_local(d);
        }
    }
    if let Ok(d) = NaiveDateTime::parse_from_str(s, "%a, %d %b %Y %H:%M:%S GMT") {
        return d.and_utc().timestamp_millis() as f64;
    }
    if let Some(c) = cap(r"^(\d{1,4})[-/.](\d{1,2})[-/.](\d{1,4})$", s, false) {
        let a = c[1].parse::<i32>().unwrap();
        let b = c[2].parse::<u32>().unwrap();
        let d = c[3].parse::<i32>().unwrap();
        let (y, m, day) = if a >= 100 {
            (a, b, d as u32)
        } else {
            (
                if d < 50 {
                    2000 + d
                } else if d < 100 {
                    1900 + d
                } else {
                    d
                },
                a as u32,
                b,
            )
        };
        return stamp(y, m, day, 0, 0, 0, 0, None).unwrap_or(0.);
    }
    let month = matches("[a-zA-Z]+", s, false).into_iter().find_map(|s| {
        let p = s.to_ascii_lowercase();
        if p.len() < 3 {
            return None;
        }
        [
            "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
        ]
        .iter()
        .position(|&s| s == &p[..3])
        .map(|i| i as u32 + 1)
    });
    if let Some(month) = month {
        let nums: Vec<i32> = matches(r"\d+", s, false)
            .iter()
            .filter_map(|s| s.parse().ok())
            .collect();
        if nums.len() >= 2 {
            let (y, day) = if nums[0] >= 100 {
                (nums[0], nums[1])
            } else {
                (nums[1], nums[0])
            };
            let y = if y < 50 {
                2000 + y
            } else if y < 100 {
                1900 + y
            } else {
                y
            };
            return stamp(y, month, day as u32, 0, 0, 0, 0, None).unwrap_or(0.);
        }
    }
    if test(r"^[+-]?\d{1,3}$", s, false) {
        let n = s.parse::<i32>().unwrap().abs();
        let (y, m) = if n == 0 {
            (2000, 1)
        } else if n <= 12 {
            (2001, n as u32)
        } else if n < 32 {
            return 0.;
        } else if n < 50 {
            (2000 + n, 1)
        } else if n < 100 {
            (1900 + n, 1)
        } else {
            (n, 1)
        };
        return stamp(y, m, 1, 0, 0, 0, 0, None).unwrap_or(0.);
    }
    0.
}
fn key(v: &Value, mode: &str) -> f64 {
    match mode {
        "date" => date(v.get("published_date").unwrap_or(&Value::Null)),
        "seeders" => {
            let n = v
                .get("seeders")
                .map(super::super::number)
                .unwrap_or(f64::NAN);
            if n.is_finite() {
                n
            } else {
                -1.
            }
        }
        _ => size::torrent_size(v),
    }
}
pub fn by_item<T, F: Fn(&T) -> &Value>(list: Vec<T>, mode: &str, item: F) -> Vec<T> {
    let mut keyed: Vec<_> = list
        .into_iter()
        .map(|v| {
            let k = key(item(&v), mode);
            (v, k)
        })
        .collect();
    keyed.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    keyed.into_iter().map(|(v, _)| v).collect()
}
pub fn items(list: Vec<Value>, mode: &str) -> Vec<Value> {
    by_item(list, mode, |v| v)
}
