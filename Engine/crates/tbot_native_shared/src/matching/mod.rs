mod cache;
mod decisions;
mod evidence;
mod filter;
mod grammar;
mod lexical;
mod mojibake;
mod policy;
mod size;
mod tables;
mod variants;
use super::{js_string, js_trim as trim, js_whitespace as space, string_or_empty as text, truthy};
use serde_json::{json, Value};
use unicode_normalization::UnicodeNormalization;
pub use variants::title_variants;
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
        "filter-tv.statedSeason" => json!(policy::stated_season(&text(a(0)))),
        "search-query.hasCjkChars" => json!(text(a(0)).chars().any(
            |c| matches!(c,'\u{3400}'..='\u{9fff}'|'\u{3040}'..='\u{30ff}'|'\u{ac00}'..='\u{d7af}')
        )),
        "search-query.meetsMinQueryLength" => json!(trim(&text(a(0))).chars().count() >= 2),
        "stack-match.normalizeWords" => json!(normalize_words(&text(a(0)))),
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
        _ => return None,
    };
    Some(Ok(result))
}
