use super::{arg, string_or_empty};
use serde_json::{json, Value};
use unicode_normalization::UnicodeNormalization;
mod clean;
pub use clean::clean_title_for_poster_lookup;
mod tv;
fn re(p: &str) -> std::sync::Arc<regex::Regex> {
    super::cached_regex(&p.replace("\\b", "(?-u:\\b)").replace("\\d", "[0-9]"))
}
fn strip(p: &str, s: &str, to: &str) -> String {
    re(p).replace_all(s, to).into_owned()
}
fn squash(s: &str) -> String {
    strip(r"\s+", s, " ")
        .trim_matches(super::js_whitespace)
        .into()
}
fn punctuation(s: &str) -> String {
    strip(r#"[._+\-/:,;!@#%^&*()|\[\]{}：；""''`~?<>_]"#, s, " ")
}
fn latin_junk(t: &str) -> bool {
    let x = t.to_lowercase();
    x.is_empty()||clean::is_standalone_junk(&x)||re(r"(?i)^(?:(?:19|20)\d{2}|v\d+|\d+x[a-z]+|\d{3,4}p|s\d{1,2}(?:e\d{1,3})?|e\d{1,3}|\d+ch)$|^(?:aac|dts|ddp|eac3|ac3|dd|truehd|lpcm|flac|mp3)\d").is_match(&x)
}
fn cjk_junk(t: &str) -> String {
    let mut s = t.to_owned();
    for p in [
        "中英德字幕|中英字幕|中德字幕|特效字幕|简繁字幕|字幕组",
        "字幕",
        "[国國美日韩韓德法英俄台港内內陆陸]版",
        "原盘|原盤|蓝光原盘|藍光原盤|蓝光|藍光",
        "双语|雙語|国语|國語|粤语|粵語|英语|英語|德语|日语|韩语|韓語",
        "中英德|英德|中英|中德|中日|中韩|中美",
        "高清|超清|杜比视界|杜比全景声|双版本|未删减|未刪減|删减版|刪減版|完整版|收藏版|导演剪辑版",
        "内封|内嵌|外挂|中字|英字",
    ] {
        s = strip(p, &s, " ")
    }
    squash(&s)
}
fn looks(s: &str) -> bool {
    s.split_whitespace()
        .filter(|t| !latin_junk(t) && !re(r"^\d+$").is_match(t) && !cjk_junk(t).is_empty())
        .any(|t| {
            re(r"[\u{4e00}-\u{9fff}\u{3040}-\u{30ff}\u{ac00}-\u{d7af}]").is_match(t)
                || (re(r"(?i)[a-z]").is_match(t) && t.encode_utf16().count() >= 2)
        })
}
fn latin(s: &str) -> String {
    punctuation(s)
        .split_whitespace()
        .filter(|t| !latin_junk(t))
        .collect::<Vec<_>>()
        .join(" ")
}
fn candidates(raw: &str) -> Vec<String> {
    let mut s = raw.to_owned();
    for p in [
        r"【[^】]*】",
        r"\[[^\]]*\]",
        r"\{[^}]*\}",
        r"（[^）]*）",
        r"\([^)]*\)",
        r"[._]",
    ] {
        s = strip(p, &s, " ")
    }
    s = squash(&s);
    if s.is_empty() {
        return vec![];
    }
    let r =
        re(r"[0-9]*[\u{3000}-\u{9fff}\u{3040}-\u{30ff}\u{ac00}-\u{d7af}\u{f900}-\u{faff}]+[0-9]*");
    let runs = r
        .find_iter(&s)
        .map(|m| m.as_str().to_owned())
        .collect::<Vec<_>>();
    let mut lp = squash(&r.replace_all(&s, " "));
    if !runs.is_empty() {
        lp = strip(r"^\d{1,2}\s+", &lp, "")
    }
    let mut out = vec![];
    if !lp.is_empty() && re(r"(?i)[a-z]").is_match(&lp) {
        let l = latin(&lp);
        if looks(&l) {
            out.push(l)
        }
    }
    if !runs.is_empty() {
        let c = squash(
            &runs
                .iter()
                .map(|r| cjk_junk(&strip("[：；、，]", r, " ")))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" "),
        );
        if !c.is_empty() && looks(&c) && !out.contains(&c) {
            out.push(c)
        }
    }
    if out.is_empty() {
        let l = latin(&s);
        if looks(&l) {
            out.push(l)
        }
    }
    out
}
fn norm(s: &str) -> String {
    strip(
        r"[^\p{L}\p{N}]",
        &s.nfkc()
            .collect::<String>()
            .to_lowercase()
            .replace('&', " and "),
        "",
    )
}
fn release_queries(v: &Value) -> Result<Value, String> {
    let s = string_or_empty(v).nfkc().collect::<String>();
    let units = s
        .trim_matches(super::js_whitespace)
        .encode_utf16()
        .take(500)
        .collect::<Vec<_>>();
    let split = units
        .last()
        .copied()
        .filter(|u| (0xd800..=0xdbff).contains(u));
    let marker = (0xe000..=0xf8ff)
        .filter_map(char::from_u32)
        .find(|c| !s.contains(*c))
        .unwrap_or('\u{e000}');
    let raw = if split.is_some() {
        let mut s = String::from_utf16_lossy(&units[..units.len() - 1]);
        s.push(marker);
        s
    } else {
        String::from_utf16_lossy(&units)
    };

    let raw = strip(
        r"(?i)^\s*【[^】]*发布\s+(?:www\.)?[a-z0-9.-]+\.[a-z]{2,}\s*】\s*",
        &raw,
        "",
    );

    let raw = match super::matching::strip_release_wrappers(&raw) {
        bare if re(r"[\p{L}\p{N}]").is_match(&bare) => bare,
        _ => raw,
    };
    let tv_pattern = r"(?i)\bS\d{1,3}(?:E\d{1,3})?\b|\bseason\s*\d+|\b\d{1,2}x\d{2}\b|第[\d一二三四五六七八九十]+[季集]|[全共]\d+集";
    let tv = re(tv_pattern).is_match(&raw);

    static YRS: std::sync::LazyLock<fancy_regex::Regex> = std::sync::LazyLock::new(|| {
        fancy_regex::Regex::new(r"(?:^|[^0-9])((?:19|20)[0-9]{2})(?![0-9])").unwrap()
    });
    static PREFIX_END: std::sync::LazyLock<fancy_regex::Regex> = std::sync::LazyLock::new(|| {
        fancy_regex::Regex::new(r"(?i)(?:[.\s_(\[]+)(?:19|20)[0-9]{2}(?=[.\s_)\]]|$)|(?<![a-zA-Z0-9_])(?:2160p|1080p|720p|4K|BluRay|WEB-DL)(?![a-zA-Z0-9_])").unwrap()
    });
    let yrs = &*YRS;
    let mut years = vec![];
    for c in yrs.captures_iter(&raw).flatten() {
        let m = c.get(0).unwrap();
        let y = c.get(1).unwrap().as_str().to_owned();
        if m.start() > 0 && re(r"[\p{L}\p{N}]").is_match(&raw[..m.start()]) && !years.contains(&y) {
            years.push(y)
        }
    }
    let mut stem = strip(
        r"(?i)\.(mkv|mp4|avi|iso|ts|m2ts|mov|wmv|flv|rmvb|webm|m4v|srt|ass|ssa|sub|nfo|txt)$",
        &raw,
        "",
    );

    stem = strip(r"[\[【]\s*[全共]\s*\d+\s*集\s*[\]】]", &stem, " ");
    let cuts = re(tv_pattern);
    if let Some(m) = cuts.find(&stem) {
        let tail = &stem[m.end()..];
        let end = tail
            .find(['\n', '\r', '\u{2028}', '\u{2029}'])
            .map_or(stem.len(), |p| m.end() + p);
        stem.replace_range(m.start()..end, "")
    }
    let p = &*PREFIX_END;
    let raw_prefix = p
        .find(&stem)
        .unwrap()
        .map_or(stem.as_str(), |m| &stem[..m.start()]);
    let tidy = |s: &str| {
        strip(r"[\[\]()]", &strip(r"[._]", s, " "), " ")
            .trim_matches(super::js_whitespace)
            .to_owned()
    };

    let is_year = |s: &str| re(r"^[.\s_(\[]*(?:19|20)\d{2}$").is_match(s);
    let fuller = match p.find(&stem).ok().flatten() {
        Some(first) if is_year(first.as_str()) => p
            .find_from_pos(&stem, first.end())
            .ok()
            .flatten()
            .filter(|next| next.start() == first.end() && is_year(next.as_str()))
            .map(|next| tidy(&stem[..next.start()])),
        _ => None,
    };
    let prefix = tidy(raw_prefix);
    let parts = re(r"\s+[-–—]\s+")
        .split(&prefix)
        .map(super::js_trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let parts = if parts.len() > 1 && parts.len() <= 3 {
        parts
    } else {
        vec![]
    };
    let mut all: Vec<String> = fuller.into_iter().collect();
    all.push(prefix.clone());
    all.extend(parts.clone());

    all.extend(candidates(raw_prefix));
    all.push(clean::clean_title_for_poster_lookup(&stem));
    let mut queries = vec![];
    let mut known = vec![];
    for q in all {
        let n = norm(&q);
        if !q.is_empty() && !n.is_empty() && !known.contains(&n) {
            known.push(n);
            queries.push(q)
        }
        if queries.len() == 4 {
            break;
        }
    }
    let out = json!({"queries":queries,"year":years.first().cloned().unwrap_or_default(),"yearHints":years,"titleParts":parts,"combinedTitle":prefix,"tv":tv});

    if split.is_some() {
        serde_json::from_str(&out.to_string().replace(marker, "")).map_err(|e| e.to_string())
    } else {
        Ok(out)
    }
}
pub fn dispatch(p: &str, a: &[Value]) -> Option<Result<Value, String>> {
    if p == "cloud-posters.releaseQueries" {
        Some(release_queries(arg(a, 0)))
    } else {
        tv::dispatch(p, a)
    }
}
