use super::jsv;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

static VIDEO_NAME: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\.(mkv|mp4|avi|ts|m2ts|iso|img|rmvb|wmv|flv|m4v)$").unwrap());
static SKIP_FOLDER: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^(CERTIFICATE|BACKUP|CLIPINF|AUXDATA|JACKET|META)$").unwrap());
static PREFER_FOLDER: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^(BDMV|STREAM|PLAYLIST|VIDEO_TS|AUDIO_TS)$").unwrap());
static PICKCODE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[a-zA-Z0-9]{4,64}$").unwrap());
pub static ISO_NAME: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\.(iso|img)$").unwrap());

pub fn parse_pickcode(value: Option<&Value>) -> Option<String> {
    let text = jsv::string_or_empty(value);
    let text = text.trim();
    PICKCODE.is_match(text).then(|| text.to_string())
}

pub fn parse_play_seconds(raw: Option<&Value>) -> f64 {
    let n = jsv::number(raw);
    if !n.is_finite() || n <= 0.0 {
        return 0.0;
    }

    if n > 86400.0 && n < 100_000_000.0 {
        return (n / 1000.0).round();
    }
    js_round(n)
}

pub fn js_round(n: f64) -> f64 {
    (n + 0.5).floor()
}

pub fn mbps_from_size_duration(bytes: f64, seconds: f64) -> f64 {
    let size = if bytes.is_nan() { 0.0 } else { bytes };
    let secs = if seconds.is_nan() { 0.0 } else { seconds };
    if size <= 0.0 || secs <= 0.0 {
        return 0.0;
    }
    js_round(size * 8.0 / secs / 1e6 * 10.0) / 10.0
}

pub fn is_cloud_video_file(it: &Value) -> bool {
    let iv = it.get("iv");
    if matches!(
        iv,
        Some(Value::Number(_) | Value::String(_) | Value::Bool(_))
    ) && jsv::number(iv) == 1.0
    {
        return true;
    }
    let name = jsv::first_truthy(&[it.get("n"), it.get("name")]);
    VIDEO_NAME.is_match(&jsv::string_or_empty(name))
}

#[derive(Debug, PartialEq)]
pub enum FolderKind {
    Skip,
    Prefer,
    Normal,
}

pub fn folder_enqueue_kind(name: &str) -> FolderKind {
    let n = name.trim();
    if SKIP_FOLDER.is_match(n) {
        FolderKind::Skip
    } else if PREFER_FOLDER.is_match(n) {
        FolderKind::Prefer
    } else {
        FolderKind::Normal
    }
}

static BRACKETS: Lazy<Regex> = Lazy::new(|| Regex::new(r"\[[^\]]*\]").unwrap());
static PARENS: Lazy<Regex> = Lazy::new(|| Regex::new(r"\(([^)]*)\)").unwrap());
static YEAR_ONLY: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(?:19|20)[0-9]{2}$").unwrap());
static SEPARATORS: Lazy<Regex> = Lazy::new(|| Regex::new(r"[._]+").unwrap());
static HEAD_YEAR: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^((?s:.)*?)((?-u:\b)(?:19|20)[0-9]{2}(?-u:\b))").unwrap());

static LATIN_RUN: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\p{Latin}[\p{Latin}0-9 .:'’\-]*").unwrap());
static SPACES: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());
static LEAD: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[^\p{Latin}0-9\x{4e00}-\x{9fff}]+").unwrap());
static TRAIL: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[^\p{Latin}0-9\x{4e00}-\x{9fff}]+$").unwrap());

pub fn movie_title_from_iso_name(name: &str) -> (String, String) {
    let s = ISO_NAME.replace(name, "").into_owned();
    let s = BRACKETS.replace_all(&s, " ").into_owned();

    let s = PARENS
        .replace_all(&s, |c: &regex::Captures| {
            if YEAR_ONLY.is_match(&c[1]) {
                c[0].to_string()
            } else {
                " ".to_string()
            }
        })
        .into_owned();
    let s = SEPARATORS.replace_all(&s, " ").into_owned();
    let Some(m) = HEAD_YEAR.captures(&s) else {
        return (String::new(), String::new());
    };
    let year = m[2].to_string();
    let head = &m[1];
    let latin = LATIN_RUN.find_iter(head).last().map(|m| m.as_str());
    let title = SPACES
        .replace_all(latin.unwrap_or(head), " ")
        .trim()
        .to_string();
    let title = LEAD.replace(&title, "").into_owned();
    let title = TRAIL.replace(&title, "").trim().to_string();
    (title, year)
}

static TV_EPISODE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(?-u:\b)S[0-9]{1,2}E[0-9]{1,3}(?-u:\b)").unwrap());
static TV_SEASON: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(?-u:\b)S[0-9]{1,2}(?-u:\b)").unwrap());
static TV_WORD: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(?-u:\b)(Complete|Season)(?-u:\b)").unwrap());
static TV_CHINESE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"第[0-9一二三四五六七八九十]+季").unwrap());

pub fn looks_like_tv_disc_name(s: &str) -> bool {
    TV_EPISODE.is_match(s)
        || (TV_SEASON.is_match(s) && TV_WORD.is_match(s))
        || TV_CHINESE.is_match(s)
}

pub fn movie_runtime_lookup_allowed(name: &str) -> bool {
    if looks_like_tv_disc_name(name) {
        return false;
    }
    let (title, year) = movie_title_from_iso_name(name);
    title.encode_utf16().count() >= 2 && year.len() == 4
}

pub fn iso_runtime_lookup_allowed(name: &str) -> bool {
    ISO_NAME.is_match(name) && movie_runtime_lookup_allowed(name)
}

pub struct VideoMeta {
    pub play_long: f64,
    pub size: i64,
}

pub fn video_meta_from_body(d: &Value) -> VideoMeta {
    let empty = Value::Object(Default::default());
    let data = if d.is_object() { d } else { &empty };
    let inner = match data.get("data") {
        Some(v @ Value::Object(_)) => v,
        _ => data,
    };
    let nested = match inner.get("video_meta") {
        Some(v @ Value::Object(_)) => v,
        _ => &empty,
    };
    VideoMeta {
        play_long: parse_play_seconds(
            jsv::first_truthy(&[
                inner.get("play_long"),
                data.get("play_long"),
                nested.get("play_long"),
            ])
            .or(nested.get("play_long")),
        ),
        size: jsv::int_or_zero(
            jsv::first_truthy(&[
                inner.get("file_size"),
                data.get("file_size"),
                inner.get("size"),
            ])
            .or(inner.get("size")),
        ),
    }
}
