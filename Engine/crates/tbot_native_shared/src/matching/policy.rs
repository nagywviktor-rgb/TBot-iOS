use super::{evidence, grammar::*, lexical::*, normalize_words, text, truthy};
use serde_json::{json, Value};
use unicode_normalization::UnicodeNormalization;
pub fn arr(v: &Value) -> &[Value] {
    v.as_array().map_or(&[][..], Vec::as_slice)
}
pub fn strings(v: &Value) -> Vec<String> {
    arr(v).iter().map(text).collect()
}
pub fn wanted(opts: &Value) -> String {
    if truthy(&opts["exactPickMeta"]["year"]) {
        return text(&opts["exactPickMeta"]["year"]);
    }
    cap(r"\((19\d{2}|20\d{2})\)", &text(&opts["query"]), false)
        .map(|c| c[1].clone())
        .unwrap_or_default()
}
pub fn kind(opts: &Value) -> String {
    let s = text(&evidence::identity(opts)["mediaType"]);
    if s == "tv" || s == "movie" {
        s
    } else {
        String::new()
    }
}
fn calendar_date(words: &[String]) -> Option<String> {
    let weekday = match words.first()?.as_str() {
        "mon" | "monday" => Some(0),
        "tue" | "tues" | "tuesday" => Some(1),
        "wed" | "wednesday" => Some(2),
        "thu" | "thur" | "thurs" | "thursday" => Some(3),
        "fri" | "friday" => Some(4),
        "sat" | "saturday" => Some(5),
        "sun" | "sunday" => Some(6),
        _ => None,
    };
    let w = if weekday.is_some() {
        &words[1..]
    } else {
        words
    };
    if w.len() < 3 {
        return None;
    }
    let number = |s: &str| {
        test(r"^[0-9]{1,2}$", s, false)
            .then(|| s.parse::<u32>().ok())
            .flatten()
    };
    let day = |s: &str| -> Option<u32> {
        if let Some(n) = number(s) {
            return Some(n);
        }
        let c = cap(r"^([0-9]{1,2})(st|nd|rd|th)$", s, false)?;
        let n = c[1].parse::<u32>().ok()?;
        let suffix = if (11..=13).contains(&(n % 100)) {
            "th"
        } else {
            match n % 10 {
                1 => "st",
                2 => "nd",
                3 => "rd",
                _ => "th",
            }
        };
        (c[2] == suffix).then_some(n)
    };
    let month = |s: &str| -> Option<u32> {
        match s {
            "jan" | "january" => Some(1),
            "feb" | "february" => Some(2),
            "mar" | "march" => Some(3),
            "apr" | "april" => Some(4),
            "may" => Some(5),
            "jun" | "june" => Some(6),
            "jul" | "july" => Some(7),
            "aug" | "august" => Some(8),
            "sep" | "sept" | "september" => Some(9),
            "oct" | "october" => Some(10),
            "nov" | "november" => Some(11),
            "dec" | "december" => Some(12),
            _ => None,
        }
    };
    let (year, candidates) = if test(r"^(?:19|20)[0-9]{2}$", &w[0], false) {
        (
            w[0].clone(),
            vec![(number(&w[1]).or_else(|| month(&w[1])), day(&w[2]))],
        )
    } else if test(r"^(?:19|20)[0-9]{2}$", &w[2], false) {
        let pairs = if let Some(m) = month(&w[1]) {
            vec![(Some(m), day(&w[0]))]
        } else if let Some(m) = month(&w[0]) {
            vec![(Some(m), day(&w[1]))]
        } else {
            vec![
                (number(&w[0]), number(&w[1])),
                (number(&w[1]), number(&w[0])),
            ]
        };
        (w[2].clone(), pairs)
    } else {
        return None;
    };
    let y = year.parse::<i32>().ok()?;
    candidates
        .into_iter()
        .any(|(m, d)| {
            m.zip(d)
                .and_then(|(m, d)| chrono::NaiveDate::from_ymd_opt(y, m, d))
                .is_some_and(|date| {
                    weekday.is_none_or(|day| {
                        chrono::Datelike::weekday(&date).num_days_from_monday() == day
                    })
                })
        })
        .then_some(year)
}
pub fn tv_calendar_title(s: &str, q: &[String]) -> Option<(String, String)> {
    if q.is_empty() {
        return None;
    }
    let w = normalize_words(&tv_broadcaster_title(s, q));
    if !w.starts_with(q) {
        return None;
    }
    let at = q.len();
    let first = w.get(at)?;
    let year = if let Some(c) = cap(r"^s((?:19|20)[0-9]{2})(?:e[0-9]{1,4}){0,3}$", first, false) {
        c[1].clone()
    } else {
        calendar_date(&w[at..])?
    };
    Some((format!("{} episode", q.join(" ")), year))
}
pub fn tv_calendar_conflict(s: &str, q: &[String], opts: &Value) -> bool {
    let Some((_, year)) = tv_calendar_title(s, q) else {
        return false;
    };
    let p = evidence::identity(opts);
    arr(&p["otherWorks"]).iter().any(|o| {
        matches!(text(&o["mediaType"]).as_str(), "tv" | "movie")
            && text(&o["year"]) != text(&p["year"])
            && text(&o["year"]) == year
            && !known_seasons(opts).iter().any(|k| text(&k["year"]) == year)
    })
}
pub fn tv_part_title(s: &str, q: &[String]) -> Option<String> {
    if q.is_empty() {
        return None;
    }
    let w = normalize_words(&tv_broadcaster_title(s, q));
    if !w.starts_with(q) {
        return None;
    }
    let mut at = q.len();
    if w.get(at)
        .is_some_and(|v| test(r"^(?:19|20)\d{2}$", v, false))
    {
        at += 1
    }
    if !valid_tv_part(w.get(at)?) {
        return None;
    }
    Some(format!("{} episode", w[..at].join(" ")))
}
fn valid_tv_part(s: &str) -> bool {
    let Some(c) = cap(r"^([0-9]{1,3})of([0-9]{1,3})$", s, false) else {
        return false;
    };
    let n = c[1].parse::<u16>().unwrap();
    let total = c[2].parse::<u16>().unwrap();
    n > 0 && n <= total
}
pub fn tv_part_conflict(s: &str, q: &[String], opts: &Value) -> bool {
    if !q.is_empty() {
        let w = normalize_words(&wrappers(s));
        if let Some(at) = w.windows(q.len()).position(|v| v == q) {
            if let Some(mark) = w[..at].iter().position(|v| valid_tv_part(v)) {
                if w[..mark].iter().any(|v| {
                    !scene(v)
                        && !generic(v)
                        && !v.chars().all(|c| c.is_ascii_digit())
                        && !test(
                            r"^(?:bbc[1-4]?|pbs|itv[1-4]?|channel|one|two|three|four)$",
                            v,
                            false,
                        )
                }) {
                    return true;
                }
            }
        }
    }
    if tv_part_title(s, q).is_none() {
        return false;
    }
    let p = evidence::identity(opts);
    let ys = years(s, opts);
    arr(&p["otherWorks"]).iter().any(|o| {
        text(&o["mediaType"]) == "tv"
            && text(&o["year"]) != text(&p["year"])
            && ys.contains(&text(&o["year"]))
            && !known_seasons(opts)
                .iter()
                .any(|k| text(&k["year"]) == text(&o["year"]))
    })
}
pub fn years(s: &str, opts: &Value) -> Vec<String> {
    let w = wanted(opts);
    let pick = &opts["exactPickMeta"];
    let title = if truthy(pick) {
        [text(&pick["title"]), text(&pick["canonicalTitle"])]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        sub(
            r"\s*\((?:19|20)\d{2}\)\s*$",
            &text(&opts["query"]),
            "",
            false,
        )
    };
    let ignore = matches(r"\b\d{4}\b", &title, false)
        .into_iter()
        .filter(|s| s != &w)
        .collect::<Vec<_>>();
    let mut value = s.to_owned();
    if let Some(c) = cap(
        r"^\s*((?:19|20)\d{2})(?:[._]\s*|[._-](?:0?[1-9]|1[0-2])[._-](?:0?[1-9]|[12]\d|3[01])[._\s-]+)(?=[\p{L}])",
        &value,
        false,
    ) {
        if !w.is_empty() && c[1] != w && parse_years(&value[c[0].len()..]).contains(&w) {
            value = value[c[0].len()..].to_owned()
        }
    }
    unique(
        parse_years(&value)
            .into_iter()
            .filter(|s| !ignore.contains(s)),
    )
}
fn num(s: &str) -> f64 {
    s.parse::<f64>().unwrap_or(f64::NAN)
}
pub fn movie_year(s: &str, w: &str, opts: &Value) -> bool {
    if w.is_empty() {
        return false;
    }
    let ys: Vec<_> = years(s, opts).iter().map(|s| num(s)).collect();
    let w = num(w);
    if ys.is_empty() {
        return false;
    }
    if ys.contains(&w) {
        if test(
            r"共\s*\d+\s*部合集|\b(?:movie|film)[.\s_-]+trilogy\b",
            s,
            true,
        ) || (test("[+＋]", s, false) && test(r"\b(?:collection|pack|trilogy)\b", s, true))
        {
            return false;
        }
        return ys.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
            - ys.iter().cloned().fold(f64::INFINITY, f64::min)
            > 2.;
    }
    if arr(&evidence::identity(opts)["otherWorks"])
        .iter()
        .any(|o| {
            text(&o["mediaType"]) == "movie"
                && num(&text(&o["year"])) != w
                && ys.contains(&num(&text(&o["year"])))
        })
    {
        return true;
    }
    ys.iter().any(|y| (y - w).abs() > 1.)
}
pub fn known_seasons(opts: &Value) -> Vec<Value> {
    arr(&evidence::identity(opts)["seasons"]).iter().filter(|s|num(&text(&s["number"]))>0.&&test(r"^\d{4}$",&text(&s["year"]),false)).map(|s|json!({"number":num(&text(&s["number"])),"year":num(&text(&s["year"])),"name":text(&s["name"])})).collect()
}
// The Cloud filename parser uses the same 0…999 grammar. Reject malformed
// compounds instead of guessing from the first or last numeral.
fn ordinal(value: &str) -> Option<u16> {
    if value.is_empty() {
        return None;
    }
    if value.bytes().all(|b| b.is_ascii_digit()) {
        return value.parse().ok().filter(|n| *n <= 999);
    }
    fn digit(s: &str) -> Option<u16> {
        match s {
            "零" | "〇" => Some(0),
            "一" => Some(1),
            "二" | "两" | "兩" => Some(2),
            "三" => Some(3),
            "四" => Some(4),
            "五" => Some(5),
            "六" => Some(6),
            "七" => Some(7),
            "八" => Some(8),
            "九" => Some(9),
            _ => None,
        }
    }
    fn small(s: &str, implicit: bool) -> Option<u16> {
        match s.split_once('十') {
            None => digit(s),
            Some((a, b)) => {
                let tens = if implicit && a.is_empty() {
                    1
                } else {
                    digit(a).filter(|n| *n != 0)?
                };
                let ones = if b.is_empty() {
                    0
                } else {
                    digit(b).filter(|n| *n != 0)?
                };
                Some(tens * 10 + ones)
            }
        }
    }
    let Some((a, b)) = value.split_once('百') else {
        return small(value, true);
    };
    let hundreds = 100 * digit(a).filter(|v| *v > 0)?;
    if b.is_empty() {
        return Some(hundreds);
    }
    if let Some(ones) = b.strip_prefix(['零', '〇']) {
        return Some(hundreds + digit(ones).filter(|n| *n > 0)?);
    }
    Some(hundreds + small(b, false).filter(|n| *n >= 10)?)
}

pub fn stated_season(s: &str) -> f64 {
    let s = s.nfkc().collect::<String>();
    if test(
        r"(?:^|[^a-z0-9])s(?:eason)?[._\s]*\d{1,3}\s*[-–—~+&至到]\s*s?\d{1,3}(?!\d|p|bit|fps|k)|\bseasons\b|[0-9零〇一二两兩三四五六七八九十百](?:\s*季)?\s*[-–—~+&到至、]\s*第?[0-9零〇一二两兩三四五六七八九十百]+\s*季",
        &s,
        true,
    ) {
        return 0.;
    }
    let pattern = rx(
        r"(?:^|[^a-z0-9])s([0-9]{1,3})(?:[.\s_-]*e\d{1,4}(?:v\d+)?(?:e\d{1,4})*)?(?=$|[^a-z0-9])|(?:^|[^a-z0-9])season[.\s_-]*([0-9]{1,3})(?=$|[^a-z0-9])|第\s*([0-9零〇一二两兩三四五六七八九十百]+)\s*季|(?:^|[^0-9])([0-9]{1,2})x\d{2,3}(?=$|[^0-9])",
        true,
    );
    let mut found = None;
    for capture in pattern.captures_iter(&s) {
        let Ok(capture) = capture else { return 0. };
        let Some(n) = (1..=4)
            .find_map(|i| capture.get(i))
            .and_then(|m| ordinal(m.as_str()))
        else {
            return 0.;
        };
        if found.is_some_and(|other| other != n) {
            return 0.;
        }
        found = Some(n);
    }
    f64::from(found.unwrap_or_default())
}

pub(super) fn season_conflict(title: &str, opts: &Value) -> bool {
    let pick = evidence::identity(opts);
    if pick["mediaType"] != "tv"
        || pick["seasonCountTrusted"] == false
        || !truthy(&pick["title"])
        || !(truthy(&pick["id"]) || truthy(&pick["imdbId"]))
    {
        return false;
    }
    let Some(count) = pick["seasonCount"]
        .as_u64()
        .filter(|n| (1..=999).contains(n))
    else {
        return false;
    };
    let n = stated_season(title);
    if n <= count as f64 {
        return false;
    }
    // Concrete scheduled/alternate seasons override a summary count.
    !arr(&pick["seasons"])
        .iter()
        .any(|s| num(&text(&s["number"])) == n)
        && !test(
            r"\b(?:specials?|ovas?|oads?|cour|part|split|absolute|upcoming|preview|trailer)\b|特别篇|特別篇|番外|预告|預告",
            title,
            true,
        )
}

fn episode_name_years(s: &str) -> String {
    let Some(m) = rx(
        r"(?:^|[^a-z0-9])(?:s\d{1,2}[.\s_-]*e\d{1,4}|\d{1,2}x\d{2,3})(?=$|[^a-z0-9])",
        true,
    )
    .find(s)
    .expect("episode") else {
        return s.to_owned();
    };
    let (head, tail) = s.split_at(m.end());
    let tail = rx(r"\b(?:19|20)\d{2}[\s._-]+([A-Za-z][A-Za-z0-9']*)", false).replace_all(
        tail,
        |c: &fancy_regex::Captures<str>| {
            if scene(&c[1].to_lowercase()) {
                c[0].to_owned()
            } else {
                format!(" {}", &c[1])
            }
        },
    );
    format!("{head}{tail}")
}
pub fn tv_year(s: &str, w: &str, opts: &Value) -> bool {
    if w.is_empty() {
        return false;
    }
    if let Some((_, year)) =
        tv_calendar_title(s, &query_tokens(&text(&opts["exactPickMeta"]["title"])))
    {
        return num(&year) < num(w) - 2.;
    }
    let s = &episode_name_years(s);
    let ys: Vec<_> = years(s, opts).iter().map(|s| num(s)).collect();
    let p = num(w);
    if ys.is_empty() {
        return false;
    }
    let seasons = known_seasons(opts);
    let season = stated_season(s);
    let special = evidence::tv_special_marker(&evidence::content_text(&json!(s), opts));
    if !special && season != 0. && !season.is_nan() && ys.len() == 1 && (ys[0] - p).abs() > 1. {
        if let Some(k) = seasons
            .iter()
            .find(|v| v["number"].as_f64() == Some(season))
        {
            return (ys[0] - k["year"].as_f64().unwrap()).abs() > 1.
                && !seasons.iter().any(|v| v["year"].as_f64() == Some(ys[0]));
        }
        if season == 1. {
            return true;
        }
    }
    if evidence::has_episodes(&json!(evidence::content_text(&json!(s), opts)))
        || evidence::tv_special_marker(&evidence::content_text(&json!(s), opts))
    {
        ys.iter().all(|y| *y < p - 2.)
    } else {
        ys.iter().all(|y| (y - p).abs() > 1.)
    }
}
pub fn strip_seasons(s: &str, opts: &Value) -> String {
    let mut names:Vec<Vec<String>>=known_seasons(opts).iter().map(|v|sub(r"^(?:season|series|part)\s+\d+\s*[:：-]\s*",&text(&v["name"]),"",true)).filter(|s|!s.is_empty()&&!test(r"^(?:season|series|part|saison|staffel|temporada|miniseries|limited series|specials?)\b[\s\dIVX:]*$",s,true)).map(|s|normalize_words(&s)).filter(|w|!w.is_empty()&&w.join("").encode_utf16().count()>=4).collect();
    names.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut out = s.to_owned();
    for name in names {
        let p = format!(
            r"(?<=[^\W_][\W_]+){}(?=[\W_]|$)",
            name.iter()
                .map(|w| regex::escape(w))
                .collect::<Vec<_>>()
                .join(r"[\W_]+")
        );
        out = one(&p, &out, " ", true)
    }
    out
}
pub fn tv_identity(s: &str, opts: &Value) -> String {
    let pick = evidence::identity(opts);
    let countries: Vec<_> = strings(&pick["countries"])
        .into_iter()
        .map(|s| if s == "GB" { "UK".into() } else { s })
        .collect();
    let head = split(
        r"\b(?:S(?:\d{1,3}|(?:19|20)[0-9]{2})(?:E\d+(?:v\d+)?)?|(?:19|20)\d{2}|1080p|2160p|720p)\b",
        s,
        true,
    )
    .first()
    .cloned()
    .unwrap_or_default();
    let country = cap(r"\b(US|UK|AU|NZ|CA)\b", &head, true).map(|c| c[1].to_uppercase());
    let others = arr(&pick["otherWorks"]);
    if let Some(c) = country {
        let other = others.iter().any(|o| {
            text(&o["mediaType"]) == "tv"
                && strings(&o["countries"])
                    .iter()
                    .any(|s| if s == "GB" { c == "UK" } else { s == &c })
        });
        if other
            && !countries.is_empty()
            && !countries.contains(&c)
            && !query_tokens(&text(&pick["title"])).contains(&c.to_lowercase())
        {
            return "adaptation".into();
        }
    }
    if evidence::tv_special_marker(&evidence::content_text(&json!(s), opts))
        && others.iter().any(|o| {
            text(&o["mediaType"]) == "tv"
                && text(&o["year"]) != text(&pick["year"])
                && years(s, opts).contains(&text(&o["year"]))
                && !known_seasons(opts)
                    .iter()
                    .any(|k| text(&k["year"]) == text(&o["year"]))
        })
    {
        return "adaptation".into();
    }
    if test(
        r"\bS0?1(?:E\d+(?:v\d+)?)?\b|\bSeason[. _-]+(?:1|one)\b|第[一1]季",
        s,
        true,
    ) && others.iter().any(|o| {
        text(&o["mediaType"]) == "tv"
            && text(&o["year"]) != text(&pick["year"])
            && years(s, opts).contains(&text(&o["year"]))
    }) {
        return "adaptation".into();
    }
    String::new()
}
pub fn suffix(s: &str, tokens: &[String]) -> bool {
    let w = normalize_words(&wrappers(s));
    if !tokens.iter().enumerate().all(|(i, s)| w.get(i) == Some(s)) {
        return false;
    }
    let s = w[tokens.len()..].join(" ");
    let s = sub(r"\ben espanol(?: latino)?\b", &s, "", true);
    let s = sub(
        r"\bdel[ ._-]+\d{1,3}[ ._-]+av[ ._-]+\d{1,3}\b",
        &s,
        "episode",
        true,
    );
    let s = sub(
        r"\b(?:\d+|\d{1,2}x\d{2,3}|s\d+(?:e\d+(?:v\d+)?|p\d+)?|hbo|amzn|netflix|nf|bbc|mini series|miniseries|saison|staffel|stagione|temporada|episodi|seizoen|sasong|säsong|sæson|saeson|ova|oad)\b.*$",
        &s,
        "",
        true,
    );
    let s = sub(r"\b(?:all|first|second|third|fourth|fifth)\b", &s, "", true);
    let latin = tokens.iter().all(|s| test(r"^[a-z0-9]+$", s, true));
    extra_latin(&s, &[])
        .iter()
        .any(|w| !latin || test(r"^[a-z0-9]+$", w, true))
}
pub fn special(s: &str, tokens: &[String], opts: &Value) -> bool {
    let w = normalize_words(&wrappers(s));
    if tokens.is_empty() {
        return false;
    }
    let mut end = 0;
    for token in significant(tokens) {
        while w
            .get(end)
            .is_some_and(|word| generic(word) && word != &token)
        {
            end += 1
        }
        if w.get(end) != Some(&token) {
            return false;
        }
        end += 1;
    }
    let tail = &w[end..];
    let Some(at) = tail
        .iter()
        .position(|w| matches!(w.as_str(), "special" | "specials"))
    else {
        return false;
    };
    at <= 12
        && evidence::tv_special_marker(&evidence::content_text(&json!(s), opts))
        && !tail[..at].iter().any(|w| {
            matches!(
                w.as_str(),
                "confidential"
                    | "uncovered"
                    | "documentary"
                    | "retrospective"
                    | "tribute"
                    | "reunion"
                    | "bloopers"
                    | "outtakes"
            )
        })
}
#[derive(Clone)]
struct SequelQuery {
    han: std::collections::HashMap<String, Vec<u8>>,
    phrases: Vec<Vec<String>>,
    known: Vec<String>,
}
thread_local! {static QUERIES:std::cell::RefCell<Vec<std::collections::HashMap<String,std::sync::Arc<SequelQuery>>>>=const{std::cell::RefCell::new(Vec::new())};}
pub struct Batch;
impl Drop for Batch {
    fn drop(&mut self) {
        QUERIES.with(|q| {
            q.borrow_mut().pop();
        });
    }
}
pub fn batch() -> Batch {
    QUERIES.with(|q| q.borrow_mut().push(Default::default()));
    Batch
}
fn han_part(tail: &str) -> Option<u8> {
    let c = cap(
        r"^\s*(?:([2-9])|第?([二三四五])部|(III|II|IV|V))(?=$|[\s.:：\[【(（_-])(?!\s*[-~～到至]\s*\d|\.\d(?:\D|$)|[ ._-]*(?i:cds?|dvd\d*|discs?|disks?|audios?)\b)",
        tail,
        false,
    )?;
    if !c[1].is_empty() {
        return c[1].parse().ok();
    }
    match if !c[2].is_empty() {
        c[2].as_str()
    } else {
        c[3].as_str()
    } {
        "二" | "II" => Some(2),
        "三" | "III" => Some(3),
        "四" | "IV" => Some(4),
        "五" | "V" => Some(5),
        _ => None,
    }
}

fn build_sequel_query(opts: &Value) -> SequelQuery {
    let pick = evidence::identity(opts);
    let names = unique(
        [
            vec![
                text(&pick["title"]),
                text(&pick["canonicalTitle"]),
                sub(
                    r"\s*\((?:19|20)\d{2}\)\s*$",
                    &text(&opts["query"]),
                    "",
                    false,
                ),
            ],
            strings(&pick["aliases"]),
            vec![text(&opts["translation"]["translated"])],
        ]
        .concat(),
    );
    let mut phrases: Vec<_> = names.iter().map(|s| normalize_words(s)).collect();
    let known = phrases.iter().map(|s| s.join(" ")).collect();
    let glued: Vec<_> = phrases
        .iter()
        .filter(|p| p.len() >= 2)
        .map(|p| vec![p.concat()])
        .collect();
    phrases.extend(glued);

    let mut han: std::collections::HashMap<String, Vec<u8>> = Default::default();
    for name in names {
        let end = name
            .find(|c: char| !matches!(c, '一'..='鿿'))
            .unwrap_or(name.len());
        if end < 2 * '一'.len_utf8() {
            continue;
        }
        if end == name.len() {
            han.entry(name).or_default();
        } else if let Some(n) = han_part(&name[end..].nfkc().collect::<String>()) {
            han.entry(name[..end].to_owned()).or_default().push(n);
        }
    }
    SequelQuery {
        han,
        phrases,
        known,
    }
}
fn sequel_query(opts: &Value) -> std::sync::Arc<SequelQuery> {
    if !QUERIES.with(|q| !q.borrow().is_empty()) {
        return std::sync::Arc::new(build_sequel_query(opts));
    }
    let pick = evidence::identity(opts);
    let key =
        serde_json::to_string(&(pick, &opts["query"], &opts["translation"]["translated"])).unwrap();
    if let Some(v) = QUERIES.with(|q| q.borrow().last().and_then(|q| q.get(&key)).cloned()) {
        return v;
    }
    let v = std::sync::Arc::new(build_sequel_query(opts));
    QUERIES.with(|q| {
        q.borrow_mut().last_mut().unwrap().insert(key, v.clone());
    });
    v
}
fn numbered(s: &str, opts: &Value) -> bool {
    if test(
        r"合集|三部曲|\b(?:collection|trilogy|duology|quadrilogy|pack)\b|\b1\s*[-~&+]\s*[2-9]\b",
        s,
        true,
    ) {
        return false;
    }
    let prepared = sequel_query(opts);
    let raw = s.nfkc().collect::<String>();
    let words = normalize_words(&raw);
    for p in &prepared.phrases {
        if p.is_empty() || !test("[a-z]", &p.join(""), false) {
            continue;
        }
        // A one-character edit in a title can change the film (e.g. II to III).
        // A conflicting part number outranks spelling recovery, even in the same year.
        if p.len() >= 2 {
            let last = p.len() - 1;
            if let Some(selected @ 2..=10) = super::variants::number(&p[last]) {
                for window in words.windows(p.len()) {
                    if window[..last] == p[..last]
                        && super::variants::number(&window[last])
                            .is_some_and(|n| n != selected && n <= 10)
                        && !prepared.known.contains(&window.join(" "))
                    {
                        return true;
                    }
                }
            }
        }
        for i in 0..words.len().saturating_sub(p.len()) {
            if words[i..i + p.len()] != p[..] {
                continue;
            }
            let next = &words[i + p.len()];
            if !["2", "3", "4", "5", "6", "7", "8", "9", "v"].contains(&next.as_str())
                || prepared
                    .known
                    .contains(&format!("{} {}", p.join(" "), next))
            {
                continue;
            }
            let after = words.get(i + p.len() + 1).map(String::as_str).unwrap_or("");
            if test(
                r"^(?:x|cd|cds|dvd\d*|discs?|disks?|audios?|in|movies?|films?)$",
                after,
                false,
            ) || (test(r"^\d$", after, false)
                && test(&format!(r"(?<![0-9]){next}\.{after}(?![0-9])"), &raw, false))
            {
                continue;
            }
            return true;
        }
    }
    prepared.han.iter().any(|(base, parts)| {
        raw.split_once(base.as_str())
            .and_then(|(_, tail)| han_part(tail))
            .is_some_and(|n| !parts.contains(&n))
    })
}
fn labeled_part(s: &str) -> Option<u8> {
    let marker = cap(
        r"(?:^|[^a-z0-9])(?:chapters?|part)[.\s_-]+([a-z]+|[1-9]\d?)(?=$|[^a-z0-9])",
        s,
        true,
    )?;
    super::variants::number(&marker[1])
}
pub fn sequel(s: &str, opts: &Value) -> bool {
    if numbered(s, opts) {
        return true;
    }
    let p = evidence::identity(opts);
    let name = if truthy(&p["canonicalTitle"]) {
        text(&p["canonicalTitle"])
    } else if truthy(&p["title"]) {
        text(&p["title"])
    } else {
        text(&opts["query"])
    };
    if let Some(candidate) = labeled_part(s) {
        match labeled_part(&name) {
            Some(selected) if candidate != selected => return true,
            None if candidate > 1 => return true,
            _ => {}
        }
    }
    let ed = r"\b(?:reloaded|revolutions|resurrections)\b";
    test(ed, s, true) && !test(ed, &name, true)
}
pub fn evaluate(s: &str, year_text: &str, year: &str, opts: &Value, tor: &Value) -> String {
    let k = kind(opts);
    if k == "movie" {
        if text(&opts["_listingType"]) == "tv"
            || evidence::has_episodes(&json!(evidence::content_text(&json!(s), opts)))
        {
            return "media_type".into();
        }
        if !year.is_empty() && !year_text.is_empty() && movie_year(year_text, year, opts) {
            return "year_conflict".into();
        }
        if sequel(s, opts) {
            return "sequel".into();
        }
    }
    if k == "tv" {
        if text(&opts["_listingType"]) == "movie" {
            return "media_type".into();
        }
        let p = evidence::identity(opts);
        let content = evidence::content_text(&json!(s), opts);
        let episodic = evidence::has_episodes(&json!(content));
        if p["isAnimation"] == json!(false) && test(r"\b(?:ova|oav|oad)\b", &content, true) {
            return "adaptation".into();
        }
        let cat = text(&tor["category"]);
        let series = text(&opts["_listingType"]) == "tv"
            || test(r"^(?:tv|tv shows?|series)$", &cat, true)
            || test(
                r"\b(?:complete|miniseries|mini[.\s-]series|tv[.\s-]series)\b|全集|剧集|全\s*\d+\s*[集话話]",
                s,
                true,
            );
        if !episodic
            && (test(r"^(?:movies?|film)$", &cat, true) || !series)
            && arr(&p["otherWorks"]).iter().any(|o| {
                text(&o["mediaType"]) == "movie" && years(s, opts).contains(&text(&o["year"]))
            })
        {
            return "adaptation".into();
        }
        let c = tv_identity(s, opts);
        if !c.is_empty() {
            return c;
        }
        if !year.is_empty() && !year_text.is_empty() && tv_year(year_text, year, opts) {
            return "year_conflict".into();
        }
    }
    String::new()
}
