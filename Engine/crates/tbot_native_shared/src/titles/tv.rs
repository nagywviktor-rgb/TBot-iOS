use super::{arg, re, string_or_empty};
use serde_json::{json, Value};
fn numeral(s: &str) -> Option<f64> {
    let digits = s
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    if !digits.is_empty() {
        return digits.parse().ok();
    }
    let c = s.chars().collect::<Vec<_>>();
    let d = |c: char| {
        "一二三四五六七八九十"
            .chars()
            .position(|n| n == c)
            .map_or(0, |i| i + 1) as f64
    };
    if c == ['十'] {
        Some(10.0)
    } else if c.first() == Some(&'十') {
        Some(10.0 + c.get(1).map_or(0.0, |x| d(*x)))
    } else if c.last() == Some(&'十') {
        Some(c.first().map_or(0.0, |x| d(*x)) * 10.0)
    } else if c.len() == 3 && c[1] == '十' {
        Some(d(c[0]) * 10.0 + d(c[2]))
    } else if c.len() == 1 && d(c[0]) > 0.0 {
        Some(d(c[0]))
    } else {
        None
    }
}
fn parse(v: &Value) -> Value {
    let s = string_or_empty(v);
    for p in [
        r"[sS](\d+)[.\s_-]*[eE](\d+)",
        r"(?:^|[^a-zA-Z0-9])(\d{1,2})[xX](\d{2,3})(?:[vV]\d+)?(?:$|[^a-zA-Z0-9])",
        r"[sS][eE][aA][sS][oO][nN][.\s_-]*(\d+)[.\s_-]*[eE][pP][iI][sS][oO][dD][eE][.\s_-]*(\d+)",
    ] {
        if let Some(c) = re(p).captures(&s) {
            return json!({"season":numeral(&c[1]),"episode":numeral(&c[2]),"type":"episode"});
        }
    }
    let season = re(r"[sS][eE][aA][sS][oO][nN][.\s_-]*(\d+)")
        .captures(&s)
        .or_else(|| re(r"(?:^|[^a-zA-Z0-9])[sS](\d+)(?:$|[^a-zA-Z0-9])").captures(&s))
        .and_then(|c| numeral(&c[1]));
    let cjk = re(r"第([0-9一二三四五六七八九十]+)季")
        .captures(&s)
        .and_then(|c| numeral(&c[1]));
    if let Some(ep) = re(r"第\s*([0-9一二三四五六七八九十]+)\s*集")
        .captures(&s)
        .and_then(|c| numeral(&c[1]))
    {
        return json!({"season":season.or(cjk),"episode":ep,"type":"episode"});
    }
    let season = season.or(cjk);
    json!({"season":season,"episode":null,"type":if season.is_some(){"season_pack"}else{"unknown"}})
}
fn valid_range_tail(tail: &str) -> bool {
    let bytes = tail.as_bytes();
    if bytes.first().is_some_and(u8::is_ascii_digit) {
        return false;
    }
    let lower = tail.to_ascii_lowercase();
    for tag in ["k", "bit", "p", "fps"] {
        if let Some(rest) = lower.strip_prefix(tag) {
            if !rest.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
                return false;
            }
        }
    }
    if bytes.len() >= 2
        && bytes[0] == b'.'
        && (bytes[1] == b'0' || bytes[1] == b'1')
        && !bytes.get(2).is_some_and(u8::is_ascii_digit)
    {
        return false;
    }
    true
}
fn range(v: &Value) -> Value {
    let s = string_or_empty(v);
    if let Some(c) =
        re(r"[sS](\d{1,2})[.\s_-]*[eE](\d{1,3})\s*[-~]\s*(?:[sS](\d{1,2})[.\s_-]*)?[eE]?(\d{1,3})")
            .captures(&s)
    {
        let end = c.get(4).unwrap().end();
        if valid_range_tail(&s[end..]) {
            let same_season = c
                .get(3)
                .is_none_or(|s2| c[1].parse::<u32>().ok() == s2.as_str().parse::<u32>().ok());
            if same_season {
                let a = c[2].parse::<u32>().unwrap();
                let b = c[4].parse::<u32>().unwrap();
                if b > a && b - a <= 100 {
                    return json!((a..=b).collect::<Vec<_>>());
                }
            } else {
                return Value::Null;
            }
        }
    }
    for (p, check_tail, need_non_alnum) in [
        (
            r"(?:^|[^a-zA-Z0-9])[eE](\d{1,3})\s*[-~]\s*[eE]?(\d{1,3})",
            true,
            true,
        ),
        (
            r"(?:^|[^a-zA-Z0-9])[eE]\s*\(\s*[eE]?(\d{1,3})\s*[-~]\s*[eE]?(\d{1,3})\s*\)",
            false,
            false,
        ),
        (
            r"(?:^|[^a-zA-Z0-9])[eE][pP]\.?[.\s_-]*\(\s*(?:[eE][pP]?\.?[.\s_-]*)?(\d{1,3})\s*[-~]\s*(?:[eE][pP]?\.?[.\s_-]*)?(\d{1,3})\s*\)",
            false,
            false,
        ),
        (
            r"(?:^|[^a-zA-Z0-9])[eE][pP]\.?[.\s_-]*(\d{1,3})\s*[-~]\s*(?:[eE][pP]?\.?[.\s_-]*)?(\d{1,3})",
            true,
            true,
        ),
        (
            r"[eE][pP][iI][sS][oO][dD][eE][sS]?[.\s_-]*\(\s*(?:[eE][pP]?\.?[.\s_-]*)?(\d{1,3})\s*[-~]\s*(?:[eE][pP]?\.?[.\s_-]*)?(\d{1,3})\s*\)",
            false,
            false,
        ),
        (
            r"[eE][pP][iI][sS][oO][dD][eE][sS]?[.\s_-]*(\d{1,3})\s*[-~]\s*(?:[eE][pP]?\.?[.\s_-]*)?(\d{1,3})",
            true,
            false,
        ),
        (r"第\s*(\d{1,3})\s*[-~至到]\s*(\d{1,3})\s*集", false, false),
    ] {
        if let Some(c) = re(p).captures(&s) {
            let end = c.get(2).unwrap().end();
            let tail = &s[end..];
            if need_non_alnum
                && tail
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
            {
                continue;
            }
            if check_tail && !valid_range_tail(tail) {
                continue;
            }
            let a = c[1].parse::<u32>().unwrap();
            let b = c[2].parse::<u32>().unwrap();
            if b > a && b - a <= 100 {
                return json!((a..=b).collect::<Vec<_>>());
            }
        }
    }
    Value::Null
}

pub(super) fn dispatch(p: &str, a: &[Value]) -> Option<Result<Value, String>> {
    let k = p.strip_prefix("tv.")?;
    Some(match k {
        "parseTv" => Ok(parse(arg(a, 0))),
        "episodeRangeFromTitle" => Ok(range(arg(a, 0))),
        "looksLikeTv" => {
            let kind = string_or_empty(arg(a, 1));
            let media = arg(a, 2);
            if media == "tv" {
                Ok(json!(true))
            } else if media == "movie" {
                Ok(json!(false))
            } else if re("[tT][vV]").is_match(&kind) {
                Ok(json!(true))
            } else if re("[mM][oO][vV][iI][eE]").is_match(&kind) {
                Ok(json!(false))
            } else if let Some(items) = arg(a, 0).as_array() {
                Ok(json!(
                    items
                        .iter()
                        .filter(|v| !parse(&v["title"])["season"].is_null()
                            || re("[tT][vV] [sS][hH][oO][wW][sS]")
                                .is_match(&string_or_empty(&v["category"])))
                        .count()
                        * 2
                        > items.len()
                ))
            } else {
                Err("TypeError: items is not iterable".into())
            }
        }
        _ => return None,
    })
}
