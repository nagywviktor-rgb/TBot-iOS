use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Identity {
    pub title: String,
    pub year: Option<u32>,
    pub media_type: String,
    pub tmdb_id: Option<u64>,
}

impl Identity {
    pub fn from_value(v: Option<&Value>) -> Self {
        let mut id: Self = v
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        id.title = id
            .title
            .chars()
            .filter(|c| !c.is_control())
            .take(300)
            .collect();
        id.year = id.year.filter(|n| (1880..=2200).contains(n));
        id.tmdb_id = id.tmdb_id.filter(|n| *n > 0 && *n < 10_000_000_000);
        if !["tv", "movie"].contains(&id.media_type.as_str()) {
            id.media_type.clear();
            id.tmdb_id = None;
        }
        id
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Episode {
    pub season: u32,
    pub episode: u32,
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("subtitle pattern")
}
static EP: Lazy<Regex> =
    Lazy::new(|| re(r"(?i)(?:\b|[._ -])s(\d{1,2})[._ -]*e(\d{1,3})(?:\b|[._ -]|$)"));
static CROSS: Lazy<Regex> =
    Lazy::new(|| re(r"(?i)(?:\b|[._ -])(\d{1,2})x(\d{1,3})(?:\b|[._ -]|$)"));
static SEASON: Lazy<Regex> = Lazy::new(|| {
    re(r"(?i)(?:\b|[._ /-])(?:s|season[ ._-]*)(\d{1,2})(?:\b|[._ /-]|$)|第\s*(\d{1,2})\s*季")
});
static ONLY_EP: Lazy<Regex> = Lazy::new(|| {
    re(r"(?i)(?:^|[._ -])(?:e|ep|episode)[._ -]*(\d{1,3})(?:\b|[._ -]|$)|第\s*(\d{1,3})\s*集")
});
static NUMBERED_EP: Lazy<Regex> = Lazy::new(|| re(r"(?i)^(?:\s*|.+?\s+-\s+)(\d{1,3})(?:[ ._-]|$)"));
static MULTI: Lazy<Regex> = Lazy::new(|| {
    re(
        r"(?i)(?:^|[^a-z0-9])(?:s\d{1,2}[._ -]*e\d{1,3}|\d{1,2}x\d{1,3}|(?:e|ep|episode)[._ -]*\d{1,3})(?:[._ -]*(?:e|ep)\d{1,3}|[-+][._ ]*(?:(?:e|ep)?\d{1,3}|\d{1,2}x\d{1,3}))+(?:[^a-z0-9]|$)",
    )
});
pub fn episode(name: &str, path: &str) -> Result<Option<Episode>, String> {
    let number = |text: &str| {
        text.parse::<u32>()
            .map_err(|_| "Episode numbers must use ASCII digits.".to_string())
    };
    if MULTI.is_match(name) {
        return Err("Combined episodes need a subtitle covering the complete file.".into());
    }
    for pattern in [&*EP, &*CROSS] {
        let found: Vec<_> = pattern.captures_iter(name).collect();
        if found.len() > 1 {
            return Err("Multiple episode identities in this filename.".into());
        }
        if let Some(c) = found.first() {
            return Ok(Some(Episode {
                season: number(&c[1])?,
                episode: number(&c[2])?,
            }));
        }
    }
    if let Some(c) = ONLY_EP.captures(name) {
        let seasons: Vec<u32> = SEASON
            .captures_iter(path)
            .filter_map(|c| c.get(1).or(c.get(2)).and_then(|m| m.as_str().parse().ok()))
            .collect();
        if let Some(s) = seasons.last() {
            return Ok(Some(Episode {
                season: *s,
                episode: number(c.get(1).or(c.get(2)).unwrap().as_str())?,
            }));
        }
        return Err("The episode is known, but its season is missing.".into());
    }

    if let Some(c) = NUMBERED_EP.captures(name) {
        let seasons: Vec<u32> = SEASON
            .captures_iter(path)
            .filter_map(|c| c.get(1).or(c.get(2)).and_then(|m| m.as_str().parse().ok()))
            .collect();
        if let Some(s) = seasons.last() {
            return Ok(Some(Episode {
                season: *s,
                episode: number(&c[1])?,
            }));
        }
    }
    Ok(None)
}

pub fn video(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, e)| {
        [
            "mkv", "mp4", "avi", "m4v", "mov", "ts", "m2ts", "wmv", "webm", "mpg", "mpeg",
        ]
        .contains(&e.to_ascii_lowercase().as_str())
    })
}
