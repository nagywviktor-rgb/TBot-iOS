use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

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
static YEAR: Lazy<Regex> = Lazy::new(|| re(r"(?:^|[ ._(\[-])((?:19|20)\d{2})(?:[ ._)\]-]|$)"));
static RES: Lazy<Regex> = Lazy::new(|| re(r"(?i)(?:^|[ ._-])(480|576|720|1080|2160)p(?:[ ._-]|$)"));
static WEB: Lazy<Regex> = Lazy::new(|| re(r"(?i)(?:^|[ ._-])web(?:[ ._-]|$)"));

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

pub fn relevant_video(
    name: &str,
    path: &str,
    pack: &str,
    supplied: &Identity,
    bytes: f64,
) -> Result<bool, String> {
    use super::super::native_shared::matching::dispatch;
    if !video(name) && !movie_folder_media(name, path, pack, supplied)? {
        return Ok(false);
    }
    let id = inferred(pack, supplied);
    let opts = serde_json::json!({"query":id.title,"exactPickMeta":{"title":id.title,"year":id.year,"mediaType":id.media_type,"id":id.tmdb_id}});
    let context = path.replace('/', " / ");
    let non_feature = dispatch(
        "filter-evidence.nonFeatureReason",
        &[serde_json::json!(context), opts.clone()],
    )
    .ok_or("Smart Filter file evidence is unavailable.")??;
    if non_feature
        .as_str()
        .is_some_and(|reason| !reason.is_empty())
    {
        return Ok(false);
    }
    let bare_episode =
        episode(name, path).ok().flatten().is_some() && episode_title(name).is_none();
    let title = if bare_episode {
        format!("{pack} / {name}")
    } else {
        name.to_string()
    };
    let verdict = dispatch(
        "stack-filter.explainSmartFilter",
        &[
            serde_json::json!([{"title":title,"size_bytes":bytes}]),
            opts,
        ],
    )
    .ok_or("Smart Filter file matching is unavailable.")??;
    Ok(verdict["kept"]
        .as_array()
        .is_some_and(|rows| !rows.is_empty()))
}

pub fn movie_folder_media(
    name: &str,
    path: &str,
    pack: &str,
    supplied: &Identity,
) -> Result<bool, String> {
    use super::super::native_shared::matching::dispatch;
    if supplied.media_type != "movie"
        || !(video(name)
            || name
                .rsplit_once('.')
                .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("iso")))
    {
        return Ok(false);
    }
    let episodic = dispatch("filter-evidence.hasEpisodes", &[serde_json::json!(path)])
        .ok_or("Smart Filter episode evidence is unavailable.")??;
    if episodic.as_bool() != Some(false) || !matches!(episode(name, path), Ok(None)) {
        return Ok(false);
    }
    let id = inferred(pack, supplied);
    let opts = serde_json::json!({"query":id.title,"exactPickMeta":{"title":id.title,"year":id.year,"mediaType":"movie","id":id.tmdb_id}});
    let context = path.replace('/', " / ");
    let reason = dispatch(
        "filter-evidence.nonFeatureReason",
        &[serde_json::json!(context), opts],
    )
    .ok_or("Smart Filter file evidence is unavailable.")??;
    Ok(reason.as_str() == Some(""))
}

pub fn media_type(name: &str, supplied: &Identity) -> &'static str {
    if supplied.media_type == "tv" {
        return "tv";
    }
    if supplied.media_type == "movie" {
        return "movie";
    }
    let episodic = super::super::native_shared::matching::dispatch(
        "filter-evidence.hasEpisodes",
        &[serde_json::json!(name)],
    )
    .and_then(Result::ok)
    .and_then(|v| v.as_bool())
    .unwrap_or(false);
    if episodic {
        "tv"
    } else {
        ""
    }
}

pub fn sidecar(name: &str) -> Result<String, String> {
    let (stem, _) = name.rsplit_once('.').ok_or("Video extension is missing.")?;
    let out = format!("{stem}.en.srt");
    if out.len() > 255 || out.contains(['/', '\\', '\r', '\n', '\0', '"']) {
        return Err("The matching subtitle filename cannot be uploaded safely.".into());
    }
    Ok(out)
}

pub fn existing_english(video: &str, other: &str) -> bool {
    let stem = video
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(video)
        .to_lowercase();
    let lower = other.to_lowercase();
    static LANGUAGE: Lazy<Regex> = Lazy::new(|| {
        re(r"^(?:en|eng|english)(?:[-_](?:us|gb|uk|au|ca))?(?:[._ -](?:sdh|hi|cc))?$")
    });
    let Some((basename, _)) = lower.rsplit_once('.') else {
        return false;
    };
    subtitle_file(&lower)
        && basename
            .strip_prefix(&format!("{stem}."))
            .is_some_and(|language| LANGUAGE.is_match(language))
}

pub fn subtitle_file(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        ["srt", "ass", "ssa", "vtt", "sub"].contains(&ext.to_ascii_lowercase().as_str())
    })
}

fn english_tag(token: &str) -> bool {
    static CHINESE: Lazy<Regex> =
        Lazy::new(|| re(r"^[中简繁簡]?英[中简繁簡]?(?:文|语|語|双语|雙語|字幕)*$"));
    ["en", "eng", "english"].contains(&token) || CHINESE.is_match(token)
}

fn tokens(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn english_in_download(name: &str, folders: &[&str]) -> bool {
    if !subtitle_file(name) {
        return false;
    }
    let partial = |t: &String| ["forced", "foreign"].contains(&t.as_str());
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let words = tokens(stem);
    let tail = &words[words.len().saturating_sub(3)..];
    if tail.iter().any(partial) {
        return false;
    }

    let short: Vec<Vec<String>> = folders
        .iter()
        .map(|folder| tokens(folder))
        .filter(|words| words.len() <= 3)
        .collect();
    if short.iter().any(|words| words.iter().any(partial)) {
        return false;
    }
    tail.iter().any(|t| english_tag(t))
        || short
            .iter()
            .any(|words| words.iter().any(|t| english_tag(t)))
}

fn names_episodes(text: &str) -> bool {
    MULTI.is_match(text) || EP.is_match(text) || CROSS.is_match(text)
}

fn named_episode(text: &str) -> Option<Episode> {
    if MULTI.is_match(text) {
        return None;
    }
    for pattern in [&*EP, &*CROSS] {
        let found: Vec<_> = pattern.captures_iter(text).collect();
        match found.as_slice() {
            [] => continue,
            [c] => {
                return Some(Episode {
                    season: c[1].parse().ok()?,
                    episode: c[2].parse().ok()?,
                })
            }
            _ => return None,
        }
    }
    None
}

#[derive(Clone, Debug)]
pub struct DownloadSubtitle {
    pub shown: String,
    episode: Option<Episode>,
    episodic: bool,
    extras: bool,
}

impl DownloadSubtitle {
    pub fn from_path(path: &str) -> Option<Self> {
        let parts: Vec<&str> = path.split('/').collect();
        let (name, above) = parts.split_last()?;
        let folders = above.get(1..).unwrap_or_default();
        if !english_in_download(name, folders) {
            return None;
        }
        Some(Self {
            shown: parts
                .get(1..)
                .filter(|rest| !rest.is_empty())
                .map_or_else(|| name.to_string(), |rest| rest.join("/")),

            episode: named_episode(name)
                .or_else(|| folders.last().and_then(|folder| named_episode(folder))),
            episodic: names_episodes(name)
                || folders.last().is_some_and(|folder| names_episodes(folder)),
            extras: folders.iter().any(|folder| {
                [
                    "extras",
                    "extra",
                    "featurettes",
                    "featurette",
                    "bonus",
                    "behindthescenes",
                    "deletedscenes",
                    "interviews",
                    "trailers",
                    "trailer",
                    "sample",
                    "samples",
                ]
                .contains(&norm(folder).as_str())
            }),
        })
    }

    pub fn serves(&self, episode: Option<&Episode>, movie: bool) -> bool {
        if self.extras {
            return false;
        }
        match episode {
            Some(episode) => self.episode.as_ref() == Some(episode),
            None => movie && self.episode.is_none() && !self.episodic,
        }
    }
}

pub(super) fn norm(s: &str) -> String {
    s.nfkc()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .collect()
}
fn release(s: &str) -> String {
    let s = s
        .rsplit_once('.')
        .filter(|(_, e)| {
            ["srt", "mkv", "mp4", "avi", "ass"].contains(&e.to_ascii_lowercase().as_str())
        })
        .map(|(s, _)| s)
        .unwrap_or(s);
    norm(s)
}
fn source(s: &str) -> &'static str {
    let n = norm(s);
    if n.contains("bluray") || n.contains("bdrip") || n.contains("brrip") || n.contains("bdremux") {
        "bluray"
    } else if n.contains("webdl") || n.contains("webrip") {
        "web"
    } else if n.contains("hdtv") {
        "hdtv"
    } else if n.contains("dvd") {
        "dvd"
    } else if [&*EP, &*CROSS, &*YEAR, &*RES]
        .iter()
        .any(|pattern| pattern.find(s).is_some_and(|m| WEB.is_match(&s[m.end()..])))
    {
        "web"
    } else {
        ""
    }
}
fn edition(s: &str) -> String {
    let n = norm(s);
    [
        "extended",
        "directorscut",
        "unrated",
        "theatrical",
        "finalcut",
    ]
    .iter()
    .filter(|t| n.contains(**t))
    .copied()
    .collect::<Vec<_>>()
    .join("+")
}
fn group(s: &str) -> String {
    let s = s
        .rsplit_once('.')
        .filter(|(_, e)| ["srt", "mkv", "mp4", "avi"].contains(&e.to_ascii_lowercase().as_str()))
        .map(|(s, _)| s)
        .unwrap_or(s);
    s.rsplit_once('-')
        .map(|(_, g)| norm(g))
        .filter(|g| g.len() >= 2 && g.len() < 30)
        .unwrap_or_default()
}

pub fn inferred(name: &str, supplied: &Identity) -> Identity {
    let mut out = supplied.clone();
    if out.title.is_empty() {
        out.title = super::super::native_shared::titles::clean_title_for_poster_lookup(name);
    }
    if out.year.is_none() {
        out.year = YEAR.captures(name).and_then(|c| c[1].parse().ok());
    }
    out
}

pub(super) fn movie_id_from_results(data: &Value, id: &Identity) -> Option<u64> {
    let year = id.year?;
    let ids: std::collections::BTreeSet<_> = data["data"]
        .as_array()?
        .iter()
        .filter_map(|row| {
            let f = &row["attributes"]["feature_details"];
            if !f["feature_type"]
                .as_str()
                .is_some_and(|kind| kind.eq_ignore_ascii_case("movie"))
                || f["year"].as_u64() != Some(year as u64)
                || !["title", "movie_name"]
                    .iter()
                    .filter_map(|key| f[*key].as_str())
                    .any(|title| norm(title) == norm(&id.title))
            {
                return None;
            }
            f["tmdb_id"]
                .as_u64()
                .or_else(|| f["tmdb_id"].as_str().and_then(|value| value.parse().ok()))
                .filter(|id| *id > 0 && *id < 10_000_000_000)
        })
        .collect();
    (ids.len() == 1).then(|| *ids.first().unwrap())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub file_id: u64,
    pub release: String,
    pub score: i32,
    pub hearing_impaired: bool,
    #[serde(default)]
    pub downloads: u64,
    #[serde(default)]
    pub trusted: bool,
}

fn episode_title(name: &str) -> Option<String> {
    let end = EP
        .find(name)
        .or_else(|| CROSS.find(name))
        .or_else(|| ONLY_EP.find(name))
        .map(|m| m.start())
        .or_else(|| {
            NUMBERED_EP
                .captures(name)
                .and_then(|c| c.get(1))
                .map(|m| m.start())
        })?;
    let prefix = name[..end].trim_matches([' ', '.', '_', '-']);
    if prefix.is_empty() {
        return None;
    }
    let clean = super::super::native_shared::titles::clean_title_for_poster_lookup(prefix);
    if clean.is_empty() {
        None
    } else {
        Some(norm(&clean))
    }
}

pub fn candidates_for_pack(
    data: &Value,
    id: &Identity,
    ep: Option<&Episode>,
    filename: &str,
    pack: &str,
) -> Vec<Candidate> {
    let mut out = Vec::new();
    for sub in data
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let a = &sub["attributes"];
        let f = &a["feature_details"];
        if a["language"] != "en"
            || a["foreign_parts_only"] == true
            || a["ai_translated"] == true
            || a["machine_translated"] == true
        {
            continue;
        }
        let same_id = id.tmdb_id.is_some_and(|n| {
            let value = if ep.is_some() {
                &f["parent_tmdb_id"]
            } else {
                &f["tmdb_id"]
            };
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|v| v.parse().ok()))
                == Some(n)
        });
        let same_title = ["parent_title", "movie_name", "title"]
            .iter()
            .filter_map(|k| f[*k].as_str())
            .any(|s| norm(s) == norm(&id.title));
        if !same_id && (!same_title || id.tmdb_id.is_some()) {
            continue;
        }
        if let Some(ep) = ep {
            if f["season_number"].as_u64() != Some(ep.season as u64)
                || f["episode_number"].as_u64() != Some(ep.episode as u64)
            {
                continue;
            }
        } else {
            if f["feature_type"]
                .as_str()
                .is_some_and(|t| !t.eq_ignore_ascii_case("movie"))
            {
                continue;
            }
            if !same_id && (id.year.is_none() || f["year"].as_u64() != id.year.map(|n| n as u64)) {
                continue;
            }

            if a["release"].as_str().is_some_and(|r| EP.is_match(r)) {
                continue;
            }
        }
        let r = a["release"].as_str().unwrap_or("");
        let file_edition = edition(filename);
        let pack_edition = edition(pack);
        let target_edition = if file_edition.is_empty() {
            pack_edition
        } else {
            file_edition
        };
        if target_edition != edition(r) {
            continue;
        }
        let file_source = source(filename);
        let src = if file_source.is_empty() {
            source(pack)
        } else {
            file_source
        };
        let other_src = source(r);

        let film = |s: &str| s == "bluray" || s == "web";
        if !src.is_empty()
            && !other_src.is_empty()
            && src != other_src
            && !(film(src) && film(other_src))
        {
            continue;
        }
        let exact = release(filename) == release(r);
        let file_group = group(filename);
        let g = if file_source.is_empty() || file_group.is_empty() {
            group(pack)
        } else {
            file_group
        };
        let same_group = !g.is_empty() && g == group(r);
        let resolution = RES
            .captures(filename)
            .or_else(|| RES.captures(pack))
            .map(|c| c[1].to_string());
        let same_res =
            resolution.is_some() && resolution == RES.captures(r).map(|c| c[1].to_string());
        let hi = a["hearing_impaired"] == true;
        let different_show = ep.is_some()
            && episode_title(filename)
                .zip(episode_title(r))
                .is_some_and(|(a, b)| a != b);
        if different_show {
            continue;
        }
        let score = if exact {
            150
        } else {
            (if same_group { 60 } else { 0 })
                + (if !src.is_empty() && src == other_src {
                    30
                } else {
                    0
                })
                + (if same_res { 15 } else { 0 })
        } + if hi { 0 } else { 5 };
        let files = a["files"].as_array();

        if let Some(files) = files.filter(|f| f.len() == 1) {
            if let Some(file_id) = files[0]["file_id"].as_u64() {
                out.push(Candidate {
                    file_id,
                    release: r.chars().take(400).collect(),
                    score,
                    hearing_impaired: hi,
                    downloads: a["download_count"].as_u64().unwrap_or(0),
                    trusted: a["from_trusted"].as_bool().unwrap_or(false),
                });
            }
        }
    }
    out.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then(b.trusted.cmp(&a.trusted))
            .then(b.downloads.cmp(&a.downloads))
            .then(a.file_id.cmp(&b.file_id))
    });
    out.dedup_by_key(|c| c.file_id);
    out.truncate(8);
    out
}

pub fn automatic(candidates: &[Candidate]) -> Option<u64> {
    candidates.first().map(|best| best.file_id)
}

pub fn validate_srt(bytes: &[u8]) -> Result<String, String> {
    if bytes.is_empty() || bytes.len() > 4 * 1024 * 1024 {
        return Err("Subtitle file is empty or too large.".into());
    }
    let text = if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        if bytes.len() % 2 != 0 {
            return Err("Invalid subtitle encoding.".into());
        }
        let le = bytes[0] == 0xff;
        let words: Vec<_> = bytes[2..]
            .chunks_exact(2)
            .map(|c| {
                if le {
                    u16::from_le_bytes([c[0], c[1]])
                } else {
                    u16::from_be_bytes([c[0], c[1]])
                }
            })
            .collect();
        String::from_utf16(&words).map_err(|_| "Invalid subtitle encoding.")?
    } else {
        String::from_utf8(bytes.to_vec())
            .map_err(|_| "Provider did not return UTF-8 SRT subtitles.")?
    };
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    static CUE: Lazy<Regex> = Lazy::new(|| {
        re(r"(?m)^\d+\s*\n\d{2}:\d{2}:\d{2},\d{3} --> \d{2}:\d{2}:\d{2},\d{3}[^\n]*\n\S")
    });
    if text.contains('\0') || text.to_ascii_lowercase().contains("<html") || !CUE.is_match(&text) {
        return Err("Provider returned invalid SRT subtitles.".into());
    }
    Ok(text)
}
