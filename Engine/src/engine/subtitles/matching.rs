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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
// Poster matching only uses unambiguous, individually numbered files.
pub fn episode(name: &str, path: &str) -> Option<Episode> {
    if MULTI.is_match(name) {
        return None;
    }
    for pattern in [&*EP, &*CROSS] {
        let mut hits = pattern.captures_iter(name);
        if let Some(hit) = hits.next() {
            if hits.next().is_some() {
                return None;
            }
            return Some(Episode {
                season: hit[1].parse().ok()?,
                episode: hit[2].parse().ok()?,
            });
        }
    }
    let hit = ONLY_EP
        .captures(name)
        .or_else(|| NUMBERED_EP.captures(name))?;
    let number =
        |c: regex::Captures<'_>| c.get(1).or_else(|| c.get(2))?.as_str().parse::<u32>().ok();
    Some(Episode {
        season: SEASON.captures_iter(path).filter_map(number).last()?,
        episode: number(hit)?,
    })
}

pub fn video(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, e)| {
        [
            "mkv", "mp4", "avi", "m4v", "mov", "ts", "m2ts", "wmv", "webm", "mpg", "mpeg",
        ]
        .contains(&e.to_ascii_lowercase().as_str())
    })
}
