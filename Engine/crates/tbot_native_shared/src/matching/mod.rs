mod cache;
mod decisions;
mod evidence;
mod filter;
mod grammar;
mod lexical;
mod mojibake;
mod policy;
mod size;
mod sort;
mod tables;
mod variants;
use serde_json::{json, Value};
use unicode_normalization::UnicodeNormalization;
pub use variants::title_variants;
fn truthy(v: &Value) -> bool {
    super::truthy(v)
}
fn js_string(v: &Value) -> String {
    super::js_string(v)
}
fn text(v: &Value) -> String {
    super::string_or_empty(v)
}
fn space(c: char) -> bool {
    super::js_whitespace(c)
}
fn trim(s: &str) -> &str {
    super::js_trim(s)
}
pub fn normalize_words(s: &str) -> Vec<String> {
    cache::strings("words", s, || {
        let s = s.replace(['\u{2018}', '\u{2019}', '\u{02bc}', '`', '\u{00b4}'], "'");
        let folded = s
            .nfkd()
            .filter(|c| !('\u{0300}'..='\u{036f}').contains(c))
            .collect::<String>()
            .to_lowercase();
        let folded = grammar::sub(
            r"(?<=\p{L})'(?=(?:s|t|re|ll|ve|d|m)(?![\p{L}\p{N}]))",
            &folded,
            "",
            false,
        );
        let punct = "._+-/:,;!@#%^&*()|[]{}\"'`~?<>";
        let prepared: String = folded
            .chars()
            .map(|c| {
                if space(c) || punct.contains(c) || matches!(c, '·' | '・') {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        let words: Vec<String> = prepared
            .split(' ')
            .filter(|s| !s.is_empty())
            .map(|s| {
                match s {
                    "ii" => "2",
                    "iii" => "3",
                    "iv" => "4",
                    "vi" => "6",
                    "vii" => "7",
                    "viii" => "8",
                    "ix" => "9",
                    "xi" => "11",
                    "xii" => "12",
                    _ => s,
                }
                .into()
            })
            .collect();
        let word = |w: &String| w.chars().count() >= 2 && w.chars().all(char::is_alphabetic);
        let mut out: Vec<String> = Vec::with_capacity(words.len());
        for (i, w) in words.iter().enumerate() {
            if matches!(w.as_str(), "s" | "t" | "re" | "ll" | "ve" | "d" | "m")
                && out.last().is_some_and(word)
                && words.get(i + 1).is_some_and(word)
            {
                out.last_mut().unwrap().push_str(w)
            } else {
                out.push(w.clone())
            }
        }
        out
    })
}
pub fn strip_release_wrappers(s: &str) -> String {
    lexical::wrappers(s)
}
pub fn strip_trailing_release_group(input: &str) -> String {
    let mut s = trim(input).to_owned();
    s = grammar::one(r"\[[^\]]*\]\s*$", &s, "", false);
    s = grammar::one(r"【[^】]*】\s*$", &s, "", false);
    s = trim(&s).to_owned();
    if let Some(c) = grammar::cap(r"^(.*?)[-.]([A-Za-z0-9][A-Za-z0-9]{1,14})$", &s, false) {
        let head = &c[1];
        let group = &c[2];
        if group
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            && grammar::test(
                r"(?:\b(?:19|20)[0-9]{2}\b|\bS[0-9]{1,2}(?:E[0-9]{1,3})?\b|\b(?:1080p|2160p|720p|480p|576p|4320p|WEB[-.]?DL|WEBRip|WEB|BluRay|Blu-Ray|HDTV|REMUX|HDR|UHD|KOREAN|CHINESE|JAPANESE|MULTI)\b)",
                head,
                true,
            )
        {
            return trim(head.trim_end_matches(|c| c == '-' || c == '.' || space(c))).to_owned();
        }
    }
    s
}
fn media_type(s: &str) -> &'static str {
    let s = s.to_lowercase();
    if s.contains("tv") {
        "tv"
    } else if s.contains("movie") {
        "movie"
    } else {
        ""
    }
}

#[inline]
pub(crate) fn cross_checking() -> bool {
    false
}
pub fn dispatch(function: &str, args: &[Value]) -> Option<Result<Value, String>> {
    match std::panic::catch_unwind(|| dispatch_inner(function, args)) {
        Ok(v) => v,
        Err(_) => Some(Err(format!(
            "Native matching could not evaluate {function}"
        ))),
    }
}
fn dispatch_inner(function: &str, args: &[Value]) -> Option<Result<Value, String>> {
    let a = |n: usize| args.get(n).unwrap_or(&Value::Null);
    let result = match function {
        "text.repairMojibake" => json!(mojibake::repair(&text(a(0)))),
        "stack-filter.stripReleaseWrappers" => json!(lexical::wrappers(&text(a(0)))),
        "stack-filter.sortItemsByMode" => {
            json!(sort::items(policy::arr(a(0)).to_vec(), &text(a(1))))
        }
        "stack-filter.mergeDuplicateTorrentRows" => return Some(filter::merge(a(0))),
        "stack-filter.diagnoseBelongs" => {
            return Some(filter::diagnose(
                a(0),
                &policy::strings(a(1)),
                &policy::strings(a(2)),
                a(3),
            ))
        }
        "stack-filter.listingCardBelongs" => {
            return Some(filter::listing(a(0), a(1)).map(|v| json!(v)))
        }
        "stack-filter.filterListingCards" => {
            if !truthy(a(2)) || !a(0).is_array() || a(0).as_array().is_some_and(|a| a.is_empty()) {
                return Some(Ok(if truthy(a(0)) {
                    a(0).clone()
                } else {
                    json!([])
                }));
            }
            let mut out = Vec::new();
            for item in policy::arr(a(0)) {
                let t = if item.is_string() {
                    item
                } else if truthy(&item["text"]) {
                    &item["text"]
                } else {
                    &item["title"]
                };
                match filter::listing(t, a(2)) {
                    Ok(true) => out.push(item.clone()),
                    Ok(false) => (),
                    Err(e) => return Some(Err(e)),
                }
            }
            json!(out)
        }
        "stack-filter.explainSmartFilter" => return Some(filter::explain(a(0), a(1))),
        "stack-filter.relevantItems" => {
            return Some(filter::relevant(a(0), a(1)).map(Value::Array))
        }
        "stack-filter.prepareItems" => {
            return Some(
                filter::relevant(a(0), a(1))
                    .map(|v| json!(sort::items(v, &text(&a(1)["sortMode"])))),
            )
        }
        "filter-tv.statedSeason" => json!(policy::stated_season(&text(a(0)))),
        "stack-filter.torrentSizeBytes" => json!(size::torrent_size(a(0))),
        "filter-evidence.identity" => evidence::identity(a(0)).clone(),
        "filter-evidence.contentText" => json!(evidence::content_text(a(0), a(1))),
        "filter-evidence.hasEpisodes" => json!(evidence::has_episodes(a(0))),
        "filter-evidence.nonFeatureReason" => json!(evidence::non_feature_reason(a(0), a(1))),
        "filter-evidence.listingFields" => evidence::listing_fields(a(0)),
        "search-query.hasCjkChars" => json!(text(a(0)).chars().any(
            |c| matches!(c,'\u{3400}'..='\u{9fff}'|'\u{3040}'..='\u{30ff}'|'\u{ac00}'..='\u{d7af}')
        )),
        "search-query.meetsMinQueryLength" => json!(trim(&text(a(0))).chars().count() >= 2),
        "stack-match.normalizeWords" => json!(normalize_words(&text(a(0)))),
        "stack-match.stripTrailingReleaseGroup" => json!(strip_trailing_release_group(&text(a(0)))),
        "stack-match.phraseMatch" => {
            let Some(w) = a(0).as_array() else {
                return Some(Err("phraseMatch words must be an array".into()));
            };
            let empty = Vec::new();
            let q = if truthy(a(1)) {
                let Some(q) = a(1).as_array() else {
                    return Some(Err("phraseMatch query must be an array".into()));
                };
                q
            } else {
                &empty
            };
            json!(!q.is_empty() && w.windows(q.len().max(1)).any(|v| v == q))
        }
        "stack-filter.categoryFromType" => json!(match media_type(&text(a(0))) {
            "tv" => "TV Shows",
            "movie" => "Movies",
            _ => "All",
        }),
        "stack-filter.mediaTypeFromSuggestion" => json!(media_type(&text(a(0)))),
        "stack-filter.pickMetaFromSearch" => {
            let kind = media_type(&text(a(1)));
            let raw = text(a(0))
                .split(space)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            if kind.is_empty() || raw.is_empty() {
                Value::Null
            } else {
                let year =
                    grammar::cap(r"\(((?:19|20)[0-9]{2})\)$", &raw, false).map(|c| c[1].clone());
                let title = if year.is_some() {
                    trim(&raw[..raw.len() - 6])
                } else {
                    &raw
                };
                if title.is_empty() {
                    Value::Null
                } else {
                    json!({"title":title,"year":year,"mediaType":kind})
                }
            }
        }
        "stack-filter.formatSearchTitle" => {
            let base = text(a(0));
            let base = trim(&base);
            let year = text(a(1));
            let y = grammar::cap(r"\b(19[0-9]{2}|20[0-9]{2})\b", &year, false);
            match y {
                Some(y)
                    if !base.is_empty()
                        && !grammar::test(r"\((?:19|20)[0-9]{2}\)$", base, false) =>
                {
                    json!(format!("{} ({})", base, &y[1]))
                }
                _ => json!(base),
            }
        }
        "stack-filter.suggestionForEnter" => {
            if let Some(list) = a(0).as_array() {
                let key = js_string(a(1));
                if key == "length" && !list.is_empty() {
                    return Some(Ok(json!(list.len())));
                }
                let index = key.parse::<usize>().ok().filter(|i| i.to_string() == key);
                index
                    .and_then(|i| list.get(i))
                    .filter(|v| truthy(v))
                    .or_else(|| list.first().filter(|v| truthy(v)))
                    .cloned()
                    .unwrap_or(Value::Null)
            } else {
                Value::Null
            }
        }
        _ => return None,
    };
    Some(Ok(result))
}
pub fn prepare_traced(
    raw: &Value,
    opts: &Value,
    input_ids: &[String],
) -> Result<Vec<super::resources::identity::Projection>, String> {
    let rows = raw.as_array().ok_or("Projection items must be an array")?;

    if rows.len() != input_ids.len() || rows.iter().any(|v| !v.is_object()) {
        return Err("Projection items and inputIds must be aligned object rows".into());
    }

    let kept = filter::keep_projections(raw, input_ids, opts)?;
    Ok(sort::by_item(kept, &text(&opts["sortMode"]), |p| &p.item))
}
