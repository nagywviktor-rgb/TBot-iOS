use super::decisions::Verdict;
mod recovery;
use super::super::resources::{identity, kind as resource_kind};
use super::{evidence, grammar::*, lexical::*, normalize_words, policy::*, size, text, truthy};
use recovery::{longer_series_name, recovery_title, short_title_prefix};
use serde_json::{json, Value};
pub(super) fn set(mut v: Value, k: &str, x: Value) -> Value {
    if !v.is_object() {
        let mut m = serde_json::Map::new();
        match &v {
            Value::Array(a) => {
                for (i, v) in a.iter().enumerate() {
                    m.insert(i.to_string(), v.clone());
                }
            }
            Value::String(s) => {
                for (i, c) in s.encode_utf16().enumerate() {
                    m.insert(
                        i.to_string(),
                        json!(char::from_u32(c as u32).unwrap_or('\u{fffd}').to_string()),
                    );
                }
            }
            _ => (),
        }
        v = Value::Object(m)
    }
    v[k] = x;
    v
}
fn known_zh(opts: &Value, zh: &[String]) -> Vec<String> {
    let p = evidence::identity(opts);
    if !truthy(&p["title"]) {
        return zh.to_vec();
    }
    let name = if truthy(&p["canonicalTitle"]) {
        text(&p["canonicalTitle"])
    } else {
        text(&p["title"])
    };
    let mut names = cjk(&name);
    names.extend_from_slice(&alias_names(&p["aliases"]).all_cjk);
    names.extend_from_slice(zh);
    names.extend(cjk(&text(&opts["translation"]["translated"])));
    let mut names = unique(names);
    names.sort_by_key(|s| std::cmp::Reverse(s.encode_utf16().count()));
    names
}
struct AliasNames {
    names: Vec<(String, bool)>,
    words: std::collections::HashSet<String>,
    each: Vec<(String, Vec<String>, Vec<String>)>,
    phrases: Vec<String>,
    all_cjk: Vec<String>,
    recovery: std::sync::OnceLock<Vec<Vec<String>>>,
}
fn name_parts(name: &str) -> (Vec<String>, Vec<String>) {
    (
        query_tokens(name),
        if test(r"[぀-ヿ]", name, false) {
            vec![]
        } else {
            cjk(name)
        },
    )
}
thread_local! {static ALIAS_NAMES:std::cell::RefCell<Vec<(Vec<String>,std::sync::Arc<AliasNames>)>>=const{std::cell::RefCell::new(Vec::new())};}
fn alias_names(v: &Value) -> std::sync::Arc<AliasNames> {
    let list = arr(v);
    let build = || {
        let aliases = strings(v);
        let mut names = unique(aliases.iter().map(|s| query_tokens(s).join(" ")));
        names.sort_by_key(|s| std::cmp::Reverse(s.encode_utf16().count()));
        let words = names
            .iter()
            .flat_map(|s| s.split(' ').map(str::to_owned))
            .collect();
        let names = names
            .into_iter()
            .map(|s| {
                (
                    format!(" {s} "),
                    s.replace(' ', "").encode_utf16().count() >= 3,
                )
            })
            .collect();
        let each = aliases
            .iter()
            .map(|a| {
                let (t, z) = name_parts(a);
                (a.clone(), t, z)
            })
            .collect();
        let phrases = aliases
            .iter()
            .map(|s| padded_phrase(s))
            .filter(|s| !s.is_empty())
            .collect();
        let all_cjk = aliases.iter().flat_map(|name| cjk(name)).collect();
        (
            aliases,
            std::sync::Arc::new(AliasNames {
                names,
                words,
                each,
                phrases,
                all_cjk,
                recovery: Default::default(),
            }),
        )
    };

    if !list.iter().all(Value::is_string) {
        return build().1;
    }
    let known = ALIAS_NAMES.with(|c| {
        c.borrow()
            .iter()
            .find(|(k, _)| {
                k.len() == list.len()
                    && k.iter()
                        .zip(list)
                        .all(|(a, b)| b.as_str() == Some(a.as_str()))
            })
            .map(|(_, n)| n.clone())
    });
    if let Some(n) = known {
        return n;
    }
    let (aliases, n) = build();
    ALIAS_NAMES.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= 8 {
            c.remove(0);
        }
        c.push((aliases, n.clone()));
    });
    n
}
fn padded_phrase(name: &str) -> String {
    super::cache::text("padded_phrase", name, || {
        let name = rx(r"\s*\((?:19|20)\d{2}\)\s*$", false).replace(name, "");
        let phrase = normalize_words(&name).join(" ");
        if phrase.is_empty() {
            String::new()
        } else {
            format!(" {phrase} ")
        }
    })
}

pub(super) fn strip_names(words: &mut String, pick: &Value, query: &Value) {
    let mut remove = |phrase: &str| {
        if !phrase.is_empty() && words.contains(phrase) {
            *words = words.replace(phrase, " ");
        }
    };
    for name in [&pick["title"], &pick["canonicalTitle"], query] {
        remove(&padded_phrase(&text(name)));
    }
    if let Some(aliases) = pick.get("aliases").filter(|v| v.is_array()) {
        for phrase in &alias_names(aliases).phrases {
            remove(phrase);
        }
    }
}

fn extra_identity(leaf: &str, q: &[String], id: &Value) -> Vec<String> {
    if arr(&id["aliases"]).is_empty() {
        return extra_latin(leaf, q);
    }
    let known = alias_names(&id["aliases"]);
    let mut s = format!(" {} ", normalize_words(&wrappers(leaf)).join(" "));
    let mut count = 0;
    for (name, long) in &known.names {
        if s.contains(name.as_str()) {
            s = s.replace(name.as_str(), " ");
            if *long {
                count += 1
            }
        }
    }
    if count >= 2 {
        return vec![];
    }
    unique(
        extra_latin(leaf, q)
            .into_iter()
            .filter(|s| !known.words.contains(s)),
    )
}
fn credit_extra(leaf: &str, q: &[String], extra: Vec<String>, opts: &Value) -> Vec<String> {
    if q.is_empty() || extra.is_empty() {
        return extra;
    }
    let id = &opts["exactPickMeta"];
    let mut names = strings(&id["creditNames"]);

    let year = wanted(opts);
    if !year.is_empty()
        && years(leaf, opts).contains(&year)
        && !test(r"\[\s*#\s*[0-9]+\s*\]|\s@\s", leaf, false)
    {
        names.extend(strings(&id["castNames"]).into_iter().take(8))
    }
    if names.is_empty() {
        return extra;
    }
    let w = normalize_words(&wrappers(leaf));
    let titles: Vec<_> = w
        .windows(q.len())
        .enumerate()
        .filter_map(|(i, s)| (s == q).then_some(i..i + q.len()))
        .collect();
    if titles.is_empty() {
        return extra;
    }
    let mut erased = vec![false; w.len()];
    for name in names.into_iter().take(12) {
        let n = normalize_words(&name);
        if !(2..=6).contains(&n.len()) {
            continue;
        }
        for (i, s) in w.windows(n.len()).enumerate() {
            if s != n || titles.iter().any(|r| i < r.end && i + n.len() > r.start) {
                continue;
            }
            erased[i..i + n.len()].fill(true);
        }
    }
    extra
        .into_iter()
        .filter(|word| {
            !w.contains(word) || w.iter().enumerate().any(|(i, s)| s == word && !erased[i])
        })
        .collect()
}
fn tv_label_extra(q: &[String], extra: Vec<String>) -> Vec<String> {
    let long = significant(q).len() >= 2;
    if extra
        .iter()
        .all(|w| matches!(w.as_str(), "bbc" | "pbs") || (long && w == "documentary"))
    {
        Vec::new()
    } else {
        extra
    }
}
fn number_in_longer_title(leaf: &str, q: &[String], year: &str, opts: &Value) -> bool {
    if q.len() != 1 || !test(r"^\d+$", &q[0], false) {
        return false;
    }
    if !year.is_empty() && years(leaf, opts).iter().any(|s| s == year) {
        return false;
    }
    let words = normalize_words(&wrappers(leaf));
    let Some(at) = words.iter().position(|s| s == &q[0]) else {
        return false;
    };
    words[..at]
        .iter()
        .any(|s| !test(r"^\d+$|^bd\d+$", s, true) && !scene(s))
}

pub fn score(leaf: &str, q: &[String], zh: &[String], opts: &Value) -> Value {
    let pick = &opts["exactPickMeta"];
    let year = wanted(opts);
    let kind = kind(opts);
    let tv = kind == "tv";
    let movie = kind == "movie";
    let sig = significant(q);
    let tight = truthy(pick) || sig.len() <= 2;
    let year_conflict = !year.is_empty()
        && if tv {
            tv_year(leaf, &year, opts)
        } else {
            movie_year(leaf, &year, opts)
        };
    let part_conflict =
        tv && (tv_part_conflict(leaf, q, opts) || tv_calendar_conflict(leaf, q, opts));
    let caption = episode_only(leaf, q);
    let en_ok = !caption
        && (zh.is_empty() || q.iter().any(|s| !test(r"[\u4e00-\u9fff]", s, false)))
        && english(leaf, q)
        && !number_in_longer_title(leaf, q, &year, opts);
    let zh_ok = chinese(leaf, zh);

    let extra = if tv {
        let name = tv_broadcaster_title(&strip_seasons(leaf, opts), q);
        let name = tv_part_title(&name, q)
            .or_else(|| tv_calendar_title(&name, q).map(|v| v.0))
            .unwrap_or(name);
        tv_label_extra(q, extra_identity(&name, q, pick))
    } else {
        let words = extra_identity(leaf, q, pick);
        if movie {
            credit_extra(leaf, q, words, opts)
        } else {
            words
        }
    };
    let known = known_zh(opts, zh);
    let left = leftover(leaf, &known);

    let allowed_extra = || {
        !caption
            && ((tv && special(leaf, q, opts))
                || (movie && presented(leaf, q, &year))
                || attributed(leaf, q, &year, tv)
                || (truthy(&opts["listingCard"]) && zh_ok)
                || (locked(leaf, q)
                    && arr(&pick["aliases"]).is_empty()
                    && !(tv && spinoff(leaf, q, &extra)))
                || alternate(leaf, q, &year)
                || (movie && explicit_alternate(leaf, q, &year))
                || (zh_ok
                    && test(
                        r"\b(?:movie|film)[.\s_-]+(?:trilogy|collection)\b",
                        leaf,
                        true,
                    )
                    && years(leaf, opts).contains(&year))
                || (en_ok
                    && test(r"\b(?:movie|film)[.\s_-]+(?:pack|collection)\b", leaf, true)
                    && test("[+＋]", leaf, false)))
    };
    let other_cjk_title = || {
        let notes = en_ok
            && !year.is_empty()
            && test(r"\[[^\]]*[一-鿿][^\]]*\]", leaf, false)
            && years(leaf, opts).contains(&year)
            && leftover(&sub(r"\[[^\]]*\]", leaf, " ", false), &known).is_empty();
        !notes
            && different_cjk(
                leaf,
                &known,
                en_ok && sig.join("").encode_utf16().count() > 2,
            )
    };
    let reason = if part_conflict {
        "work_identity"
    } else if year_conflict {
        "year_conflict"
    } else if !en_ok && !zh_ok {
        "no_title_match"
    } else if tight && !extra.is_empty() && !allowed_extra() {
        "extra_latin"
    } else if tight && other_cjk_title() {
        "leftover_cjk"
    } else {
        "kept"
    };
    json!({
        "keep": reason == "kept", "reason": reason, "leaf": leaf, "tight": tight,
        "enOk": en_ok, "zhOk": zh_ok, "extraLatin": extra,
        "leftoverCjk": left, "yearConflict": year_conflict
    })
}
fn descendant(parts: &[String], matched: Option<usize>, opts: &Value) -> Option<Value> {
    let m = matched?;
    if kind(opts) != "movie" || !truthy(&opts["exactPickMeta"]) || m >= parts.len() - 1 {
        return None;
    }
    let p = evidence::identity(opts);
    let names = unique(
        [
            vec![text(&p["title"]), text(&p["canonicalTitle"])],
            strings(&p["aliases"]),
            vec![text(&opts["translation"]["translated"])],
        ]
        .concat(),
    );
    for part in &parts[m + 1..] {
        let leaf = clean(part);
        if skip_path(&leaf) {
            continue;
        }
        let mut conflict = None;
        for name in &names {
            let (q, zh) = name_parts(name);

            if !english(&leaf, &q) && !chinese(&leaf, &zh) {
                continue;
            }
            let o = set(
                set(opts.clone(), "_canonicalPick", p.clone()),
                "exactPickMeta",
                set(
                    set(p.clone(), "title", json!(name)),
                    "canonicalTitle",
                    if truthy(&p["canonicalTitle"]) {
                        p["canonicalTitle"].clone()
                    } else {
                        p["title"].clone()
                    },
                ),
            );
            let d = score(&leaf, &q, &zh, &o);
            if !truthy(&d["enOk"]) && !truthy(&d["zhOk"]) {
                continue;
            }
            let r = overlay(&json!({"title":part}), d, &o);
            if truthy(&r["keep"]) {
                conflict = None;
                break;
            }
            if conflict.is_none() {
                conflict = Some(r)
            }
        }
        if conflict.is_some() {
            return conflict;
        }
    }
    None
}
fn overlay(tor: &Value, mut d: Value, opts: &Value) -> Value {
    if !truthy(&d["keep"]) {
        return d;
    }
    let parts = paths(&text(&tor["title"]));
    let matched = parts.iter().position(|p| clean(p) == text(&d["leaf"]));
    if let Some(c) = descendant(&parts, matched, opts) {
        return c;
    }
    let s = parts[matched.unwrap_or(parts.len().saturating_sub(2))..].join(" ");
    let y = wanted(opts);
    let year_text = if y.is_empty() {
        String::new()
    } else {
        parts[parts.len().saturating_sub(2)..]
            .iter()
            .filter(|p| {
                let dateless = sub(r"(?:19|20)\d{2}[-.][01]?\d[-.][0-3]?\d", p, " ", false);
                let ys = years(&dateless, opts);
                if ys.is_empty() || ys.contains(&y) {
                    return false;
                }
                let n: Vec<_> = ys.iter().filter_map(|s| s.parse::<i32>().ok()).collect();
                !(n.len() > 1 && n.iter().max().unwrap() - n.iter().min().unwrap() > 2)
            })
            .cloned()
            .collect::<Vec<_>>()
            .join(" ")
    };
    if !year_text.is_empty() && kind(opts) == "movie" && recovery::shortened_article(&s, opts) {
        d["keep"] = json!(false);
        d["reason"] = json!("year_conflict");
        d["yearConflict"] = json!(true);
        return d;
    }
    let common = evidence::non_feature_reason(&json!(s), opts);
    if !common.is_empty() {
        d["keep"] = json!(false);
        d["reason"] = json!(common);
        return d;
    }
    let k = kind(opts);
    if k.is_empty() {
        return d;
    }
    let r = evaluate(&s, &year_text, &y, opts, tor);
    d["policy"] = json!(k);
    if !r.is_empty() {
        d["keep"] = json!(false);
        d["reason"] = json!(r);
        d["yearConflict"] = json!(r == "year_conflict")
    }
    d
}
fn subtitle(surfaces: &[String], opts: &Value) -> Option<(String, Vec<String>)> {
    if !truthy(&opts["exactPickMeta"]) || truthy(&opts["aliasAttempt"]) || kind(opts) != "movie" {
        return None;
    }
    let p = evidence::identity(opts);
    let y = text(&p["year"]);
    let name = if truthy(&p["canonicalTitle"]) {
        text(&p["canonicalTitle"])
    } else {
        text(&p["title"])
    };
    let c = cap(r"^([^:：]+)[:：]\s*([^:：]+)$", &name, false)?;
    if !test(r"^(?:19|20)\d{2}$", &y, false) {
        return None;
    }
    let alias = super::trim(&c[2]).to_owned();
    let tokens = normalize_words(&alias);
    let content = unique(
        tokens
            .iter()
            .filter(|t| test(r"^[a-z]+$", t, true) && !generic(t) && !scene(t))
            .cloned(),
    );
    if content.len() < 2 {
        return None;
    }
    let q = query_tokens(&alias);
    let surface = surfaces.iter().find(|s| english(s, &q))?;
    if !phrase(&normalize_words(surface), &tokens) {
        return None;
    }
    let ys = years(surface, opts);
    if ys.len() != 1 || ys[0] != y {
        return None;
    }
    Some((alias, tokens))
}
fn main_title(surfaces: &[String], opts: &Value) -> Option<(String, Vec<String>)> {
    if !truthy(&opts["exactPickMeta"]) || truthy(&opts["aliasAttempt"]) || kind(opts) != "movie" {
        return None;
    }
    let p = evidence::identity(opts);
    let y = text(&p["year"]);
    if !test(r"^(?:19|20)\d{2}$", &y, false) {
        return None;
    }
    let name = if truthy(&p["canonicalTitle"]) {
        text(&p["canonicalTitle"])
    } else {
        text(&p["title"])
    };
    let parts: Vec<String> = split(
        r"\s*[:：]\s+|\s+[-–—]\s+|\s+or:?\s+(?=\()|\s+or:\s+",
        &name,
        true,
    )
    .into_iter()
    .map(|s| super::trim(&s).to_owned())
    .filter(|s| !s.is_empty())
    .collect();
    if parts.len() < 2 {
        return None;
    }
    let mut names: Vec<String> = (1..parts.len()).map(|k| parts[..k].join(" ")).collect();
    if parts.len() > 2 {
        names.push(format!("{} {}", parts[0], parts[parts.len() - 1]))
    }
    for n in names {
        let t = query_tokens(&n);
        if t.concat().chars().count() < 4 {
            continue;
        }
        if surfaces.iter().any(|s| {
            let w = normalize_words(&wrappers(s));
            w.len() > t.len() && w[..t.len()] == t[..] && w[t.len()] == y
        }) {
            return Some((n, t));
        }
    }
    None
}
fn canonical_options(opts: &Value) -> std::borrow::Cow<'_, Value> {
    use std::borrow::Cow;
    if !opts.is_object() {
        return Cow::Owned(json!({}));
    }
    if truthy(&opts["_canonicalPick"]) || !truthy(&opts["exactPickMeta"]) {
        return Cow::Borrowed(opts);
    }
    let mut copy = opts.clone();
    copy["_canonicalPick"] = opts["exactPickMeta"].clone();
    Cow::Owned(copy)
}

pub fn diagnose(tor: &Value, q: &[String], zh: &[String], opts: &Value) -> Result<Value, String> {
    if !truthy(&opts["_htmlTitleDecoded"]) {
        let raw = text(&tor["title"]);
        let decoded = decode(&raw);
        if raw != decoded {
            return diagnose(
                &set(tor.clone(), "title", json!(decoded)),
                q,
                zh,
                &set(opts.clone(), "_htmlTitleDecoded", json!(true)),
            );
        }
    }
    if !truthy(&opts["_cloudTitleNormalized"]) && resource_kind::describe(tor)["kind"] == "cloud" {
        let title = json!(resource_kind::matching_title(&text(&tor["title"])));
        return diagnose(
            &set(tor.clone(), "title", title),
            q,
            zh,
            &set(opts.clone(), "_cloudTitleNormalized", json!(true)),
        );
    }

    let canonical = canonical_options(opts);
    let opts: &Value = &canonical;
    let id = &opts["exactPickMeta"];
    let title = text(&tor["title"]);
    let reject = |r: &str| json!({"keep":false,"reason":r,"leaf":leaf(&title)});
    if test(
        r"\b(?:PC[. _-]+Game|DODI[. _-]+Repack|FitGirl|original[. _-]+(?:motion[. _-]+picture[. _-]+)?soundtrack)\b",
        &title,
        true,
    ) {
        return Ok(reject("non_video"));
    }
    let ps = paths(&title);
    let tail = ps[ps.len().saturating_sub(2)..].join(" ");
    if let Some(c) = cap(r"\btmdb(?:id)?[\s:=_-]+(\d+)\b", &tail, true) {
        if truthy(&id["id"]) && text(&id["id"]) != c[1] {
            return Ok(reject("work_identity"));
        }
    }
    let k = kind(opts);
    if k == "tv" {
        let r = tv_identity(&tail, opts);
        if !r.is_empty() {
            return Ok(reject(&r));
        }
    }
    let mut surfaces = surfaces(&title);
    let mut fallback = leaf(&title);
    if fallback.is_empty() {
        fallback = text(&tor["clean_title"])
    }
    if !fallback.is_empty()
        && !surfaces
            .iter()
            .any(|s| s.to_lowercase() == fallback.to_lowercase())
    {
        surfaces.push(fallback.clone())
    }
    let mut best = None;
    for leaf in &surfaces {
        let mut d = score(leaf, q, zh, opts);

        if k == "movie"
            && d["reason"] == "extra_latin"
            && truthy(&d["enOk"])
            && significant(q).len() >= 2
            && ps.iter().any(|raw| {
                clean(raw) == *leaf
                    && raw.contains('(')
                    && alternate(&raw.replace('(', "[").replace(')', "]"), q, &wanted(opts))
            })
        {
            d["keep"] = json!(true);
            d["reason"] = json!("kept")
        }
        if truthy(&d["keep"]) {
            let suff = k == "tv"
                && !special(leaf, q, opts)
                && tv_part_title(&strip_seasons(leaf, opts), q).is_none()
                && tv_calendar_title(&strip_seasons(leaf, opts), q).is_none()
                && suffix(&strip_seasons(leaf, opts), q);
            if !suff {
                return Ok(overlay(tor, d, opts));
            }
            if best.is_none() {
                best = Some(set(
                    set(d.clone(), "keep", json!(false)),
                    "reason",
                    json!("title_suffix"),
                ))
            }
        }
        if best.is_none() {
            best = Some(d)
        }
    }
    if truthy(id) && !truthy(&opts["aliasAttempt"]) {
        let known = alias_names(&id["aliases"]);
        let title = text(&id["title"]);
        let own = query_tokens(&title);
        let n = brand(&own);
        let unbranded = (n > 0).then(|| {
            let a = own[n..].join(" ");
            let (t, z) = name_parts(&a);
            (a, t, z)
        });
        for (alias, t, z) in known.each.iter().chain(unbranded.iter()) {
            if alias.is_empty() || *alias == title {
                continue;
            }
            if !surfaces.iter().any(|s| english(s, t) || chinese(s, z)) {
                continue;
            }
            let new_id = set(
                set(id.clone(), "title", json!(alias)),
                "canonicalTitle",
                if truthy(&id["canonicalTitle"]) {
                    id["canonicalTitle"].clone()
                } else {
                    id["title"].clone()
                },
            );
            let o = set(
                set(opts.clone(), "aliasAttempt", json!(true)),
                "exactPickMeta",
                new_id,
            );
            let d = diagnose(tor, t, z, &o)?;
            if truthy(&d["keep"]) {
                return Ok(d);
            }
        }
        for (alias, tokens) in [subtitle(&surfaces, opts), main_title(&surfaces, opts)]
            .into_iter()
            .flatten()
        {
            let d = derived(tor, opts, alias, &tokens)?;
            if truthy(&d["keep"]) {
                return Ok(d);
            }
        }
    }
    Ok(overlay(
        tor,
        best.unwrap_or_else(|| score(&fallback, q, zh, opts)),
        opts,
    ))
}
fn derived(tor: &Value, opts: &Value, alias: String, tokens: &[String]) -> Result<Value, String> {
    let id = &opts["exactPickMeta"];
    let p = evidence::identity(opts);
    let aliases = unique([strings(&p["aliases"]), vec![alias.clone()]].concat());
    let canonical = if truthy(&p["canonicalTitle"]) {
        p["canonicalTitle"].clone()
    } else {
        p["title"].clone()
    };
    let new_id = set(
        set(
            set(id.clone(), "title", json!(alias)),
            "canonicalTitle",
            canonical,
        ),
        "aliases",
        json!(aliases),
    );
    let o = set(
        set(
            set(opts.clone(), "aliasAttempt", json!(true)),
            "_canonicalPick",
            set(p.clone(), "aliases", json!(aliases)),
        ),
        "exactPickMeta",
        new_id,
    );
    diagnose(tor, tokens, &[], &o)
}
pub fn item_parts(opts: &Value) -> (Vec<String>, Vec<String>) {
    let pick = &opts["exactPickMeta"];
    let query = text(&opts["query"]);
    let primary = if truthy(&pick["title"]) {
        text(&pick["title"])
    } else {
        query.clone()
    };
    let translation = &opts["translation"];
    let translated = text(&translation["translated"]);
    let tokens = if test(r"[\u4e00-\u9fff]", &primary, false)
        && truthy(translation)
        && !test(r"[\u4e00-\u9fff]", &translated, false)
        && !translated.is_empty()
    {
        translated.clone()
    } else {
        primary
    };
    (
        query_tokens(&tokens),
        unique([cjk(&query), cjk(&text(&pick["title"])), cjk(&translated)].concat()),
    )
}
pub fn listing(input: &Value, opts: &Value) -> Result<bool, String> {
    let enriched = super::variants::with_aliases(opts);
    let opts = enriched.as_ref();
    if !truthy(opts) {
        return Ok(true);
    }
    let pick = &opts["exactPickMeta"];
    let primary = if truthy(&pick["title"]) {
        text(&pick["title"])
    } else {
        text(&opts["query"])
    };
    let mut tokens = Vec::new();
    for s in [
        primary,
        text(&opts["englishQuery"]),
        text(&opts["translation"]["original"]),
        text(&opts["translation"]["translated"]),
    ] {
        for t in query_tokens(&s) {
            if !test(r"[\u4e00-\u9fff]", &t, false) && !tokens.contains(&t) {
                tokens.push(t)
            }
        }
    }
    let zh = unique(
        [
            text(&opts["query"]),
            text(&pick["title"]),
            text(&opts["chineseQuery"]),
            text(&opts["translation"]["original"]),
            text(&opts["translation"]["translated"]),
        ]
        .iter()
        .flat_map(|s| cjk(s)),
    );
    if tokens.is_empty() && zh.is_empty() {
        return Ok(true);
    }
    let f = evidence::listing_fields(input);
    let o = set(
        set(opts.clone(), "listingCard", json!(true)),
        "_listingType",
        f["type"].clone(),
    );
    let row = json!({"title":f["title"]});
    let d = diagnose(&row, &tokens, &zh, &o)?;
    if truthy(&d["keep"]) {
        return Ok(true);
    }

    Ok(lenient(opts) && rescue_allowed(&row, d, &o))
}
pub(super) fn lenient(opts: &Value) -> bool {
    let p = &opts["exactPickMeta"];
    truthy(&opts["lessCertain"])
        && !super::trim(&text(&p["title"])).is_empty()
        && test(r"^[0-9]{4}$", &super::js_string(&p["year"]), false)
        && matches!(text(&p["mediaType"]).as_str(), "movie" | "tv")
}
fn unmarked(mut row: Value) -> Value {
    if let Some(o) = row.as_object_mut() {
        o.remove("less_certain");
        o.remove("uncertainty_reason");
    }
    row
}
pub fn tiny(tor: &Value) -> bool {
    let b = size::torrent_size(tor);
    if b > 200. * 1024. * 1024. {
        return false;
    }
    let t = text(&tor["title"]).to_lowercase();
    if test(r"\.(pdf|docx?|rtf|xlsx?|epub|mobi)$", &t, false) {
        return true;
    }
    if b > 20. * 1024. * 1024. {
        return false;
    }
    if test(r"\.(mp4|mkv|avi|ts|mov)$", &t, false) && test(r"(?:www\.|访问|更多)", &t, false) {
        return true;
    }
    test(
        r"\.(srt|ass|ssa|sub|idx|nfo|txt|jpg|jpeg|png|url)$",
        &t,
        false,
    ) || (b > 0.
        && !test(
            r"\.(?:mkv|mp4|avi|ts|mov|wmv|flv|rmvb|iso|m2ts|mpg|mpeg)$",
            &t,
            true,
        )
        && test(r"\bsubtitles?\b", &t, false))
}
pub(super) fn honest(tor: Value) -> Value {
    let b = size::torrent_size(&tor);
    let raw = if truthy(&tor["size_bytes"]) {
        &tor["size_bytes"]
    } else {
        &tor["sizeBytes"]
    };
    let d = super::super::number(raw);
    if b == 0. || b == d {
        return tor;
    }
    let st = if b >= 1024_f64.powi(4) {
        format!("{:.1} TB", b / 1024_f64.powi(4))
    } else if b >= 1024_f64.powi(3) {
        format!("{:.1} GB", b / 1024_f64.powi(3))
    } else if b >= 1024_f64.powi(2) {
        format!("{:.1} MB", b / 1024_f64.powi(2))
    } else {
        format!("{} B", b)
    };
    set(set(tor, "size_bytes", json!(b)), "size_text", json!(st))
}
pub(super) fn repaired(raw: &Value) -> Vec<Value> {
    arr(raw)
        .iter()
        .map(|tor| {
            let original = if truthy(tor) {
                tor.get("title")
            } else {
                Some(tor)
            };

            if original.and_then(Value::as_str).is_some_and(str::is_ascii) {
                return honest(tor.clone());
            }
            let title = super::mojibake::repair(&text(original.unwrap_or(&Value::Null)));
            let row = if original.and_then(Value::as_str) == Some(title.as_str()) {
                tor.clone()
            } else {
                set(tor.clone(), "title", json!(title))
            };
            honest(row)
        })
        .collect()
}
pub(super) fn prepared(raw: &Value) -> (Vec<Value>, Vec<Value>) {
    repaired(raw).into_iter().partition(|v| !tiny(v))
}
pub fn merge(raw: &Value) -> Result<Value, String> {
    let mut merged = identity::merge(raw.as_array().map(Vec::as_slice).unwrap_or(&[]), false)?;
    super::super::canonicalize_json_numbers(&mut merged);
    Ok(merged)
}
fn into_arr(v: Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a,
        _ => Vec::new(),
    }
}
pub fn explain(raw: &Value, opts: &Value) -> Result<Value, String> {
    let enriched = super::variants::with_aliases(opts);
    let opts = enriched.as_ref();
    if truthy(raw) && !raw.is_array() {
        return Err("rawItems must be an array".into());
    }
    let _batch = super::policy::batch();
    let (rest, side) = prepared(raw);
    let list = into_arr(merge(&Value::Array(
        rest.into_iter().map(unmarked).collect(),
    ))?);
    let (q, zh) = item_parts(opts);
    let passthrough = q.is_empty() && zh.is_empty();
    let mut kept = vec![];
    let mut dropped = vec![];
    for tor in &list {
        let d = if passthrough {
            let l = leaf(&text(&tor["title"]));
            json!({"keep":true,"reason":"passthrough","leaf":if l.is_empty(){text(&tor["clean_title"])}else{l},"tight":false,"enOk":true,"zhOk":true,"extraLatin":[],"leftoverCjk":[],"yearConflict":false})
        } else {
            diagnose(tor, &q, &zh, opts)?
        };
        let mut row = json!({"title":if truthy(&tor["title"]){tor["title"].clone()}else{json!("")},"source":if truthy(&tor["source"]){tor["source"].clone()}else{json!("")},"size_bytes":size::torrent_size(tor)});
        for (k, v) in d.as_object().unwrap() {
            row[k] = v.clone()
        }
        match verdict(tor, &q, &zh, opts, None, lenient(opts))? {
            Verdict::Keep => {
                row["verdict"] = json!("recommended");
                kept.push(row)
            }
            Verdict::LessCertain(reason) => {
                row["initialReason"] = row["reason"].clone();
                row["reason"] = json!(reason);
                row["keep"] = json!(true);
                row["verdict"] = json!("less_certain");
                kept.push(row)
            }
            Verdict::Drop => {
                row["verdict"] = json!("dropped");
                dropped.push(row)
            }
        }
    }
    Ok(
        json!({"passthrough":passthrough,"wouldFallback":false,"sidecarCount":side.len(),"sidecarTitles":side.iter().map(|v|v["title"].clone()).filter(truthy).take(20).collect::<Vec<_>>(),"rawCount":arr(raw).len(),"mergedCount":list.len(),"kept":kept,"dropped":dropped}),
    )
}
pub(super) fn check_row_result_boundary(raw: &Value, opts: &Value) -> Result<(), String> {
    let (q, zh) = item_parts(opts);
    if q.is_empty()
        && zh.is_empty()
        && arr(raw).iter().any(|v| {
            v.as_str()
                .is_some_and(|s| s.chars().any(|c| c.len_utf16() == 2))
        })
    {
        return Err("Original helper result contains an unrepresentable lone surrogate".into());
    }
    Ok(())
}

fn rescue_allowed(tor: &Value, diagnosis: Value, opts: &Value) -> bool {
    if !["extra_latin", "no_title_match"].contains(&diagnosis["reason"].as_str().unwrap_or("")) {
        return false;
    }
    let mut title = decode(&text(&tor["title"]));
    if resource_kind::describe(tor)["kind"] == "cloud" {
        title = resource_kind::matching_title(&title)
    }
    if recovery::ambiguous_fragment(&title, opts) {
        return false;
    }
    if diagnosis["reason"] == "no_title_match" && !recovery_title(&title, opts) {
        return false;
    }
    if diagnosis["reason"] == "extra_latin"
        && (short_title_prefix(&title, opts) || longer_series_name(&title, &diagnosis, opts))
    {
        return false;
    }
    let row = set(tor.clone(), "title", json!(title));
    truthy(&overlay(&row, set(diagnosis, "keep", json!(true)), opts)["keep"])
}
pub(super) fn keep_projections(
    raw: &Value,
    input_ids: &[String],
    opts: &Value,
) -> Result<Vec<identity::Projection>, String> {
    let enriched = super::variants::with_aliases(opts);
    let opts = enriched.as_ref();
    let _batch = super::policy::batch();
    let (rows, ids): (Vec<Value>, Vec<String>) = repaired(raw)
        .into_iter()
        .map(unmarked)
        .zip(input_ids.iter().cloned())
        .filter(|(row, _)| !tiny(row))
        .unzip();
    let mut merged = identity::merge_traced_rows(rows.into_iter(), &ids)?;
    for p in &mut merged {
        super::super::canonicalize_json_numbers(&mut p.item)
    }
    let (q, zh) = item_parts(opts);
    let options = super::decisions::options(opts);
    let forgiving = lenient(opts);

    let canonical = canonical_options(opts);
    let verdicts = each_row(&merged, |item| {
        verdict(item, &q, &zh, &canonical, options.as_deref(), forgiving)
    });
    let mut kept = Vec::with_capacity(merged.len());
    for (mut p, v) in merged.into_iter().zip(verdicts) {
        match v? {
            Verdict::Keep => kept.push(p),
            Verdict::LessCertain(reason) => {
                p.item["uncertainty_reason"] = json!(reason);
                p.item["less_certain"] = json!(true);
                kept.push(p)
            }
            Verdict::Drop => {}
        }
    }
    Ok(kept)
}
pub(super) const JUDGED: [&str; 6] = [
    "title",
    "clean_title",
    "category",
    "magnet_link",
    "magnetLink",
    "alist_path",
];
fn judged(item: &Value) -> Value {
    match item.as_object() {
        Some(o) => Value::Object(
            JUDGED
                .iter()
                .filter_map(|k| o.get(*k).map(|v| ((*k).to_owned(), v.clone())))
                .collect(),
        ),
        None => item.clone(),
    }
}
fn judge(
    item: &Value,
    row: &Value,
    q: &[String],
    zh: &[String],
    opts: &Value,
) -> Result<Value, String> {
    let d = diagnose(row, q, zh, opts)?;
    if super::cross_checking() {
        assert_eq!(
            d,
            diagnose(item, q, zh, opts)?,
            "a decision read a row field outside JUDGED"
        )
    }
    Ok(d)
}
fn verdict(
    item: &Value,
    q: &[String],
    zh: &[String],
    opts: &Value,
    options: Option<&[u8]>,
    forgiving: bool,
) -> Result<Verdict, String> {
    if q.is_empty() && zh.is_empty() {
        return Ok(Verdict::Keep);
    }
    super::decisions::cached(options, item, || {
        let row = judged(item);
        let diagnosis = judge(item, &row, q, zh, opts)?;
        if truthy(&diagnosis["keep"]) {
            let title = text(&row["title"]);
            if truthy(&opts["lessCertain"]) && season_conflict(&title, opts) {
                return Ok(Verdict::LessCertain("season_outside_known_range"));
            }
            if forgiving && recovery::shortened_article(&title, opts) {
                return Ok(Verdict::LessCertain("shortened_title"));
            }
            return Ok(Verdict::Keep);
        }
        if forgiving {
            let allowed = if super::cross_checking() {
                let projected = rescue_allowed(&row, diagnosis.clone(), opts);
                assert_eq!(
                    projected,
                    rescue_allowed(item, diagnosis, opts),
                    "a less-certain check read a row field outside JUDGED"
                );
                projected
            } else {
                rescue_allowed(&row, diagnosis, opts)
            };
            if allowed {
                return Ok(Verdict::LessCertain("alternate_title"));
            }
        }
        Ok(Verdict::Drop)
    })
}
const ROWS_PER_WORKER: usize = 32;
fn each_row<T: Send>(rows: &[identity::Projection], decide: impl Fn(&Value) -> T + Sync) -> Vec<T> {
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get() / 2)
        .clamp(1, 8)
        .min(rows.len() / ROWS_PER_WORKER);
    if workers <= 1 {
        return rows.iter().map(|p| decide(&p.item)).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        loop {
            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if i >= rows.len() {
                return done;
            }
            done.push((i, decide(&rows[i].item)))
        }
    };
    let mut out: Vec<Option<T>> = (0..rows.len()).map(|_| None).collect();
    std::thread::scope(|s| {
        let helpers: Vec<_> = (1..workers)
            .map(|_| {
                s.spawn(|| {
                    let _batch = super::policy::batch();
                    work()
                })
            })
            .collect();
        for (i, v) in work() {
            out[i] = Some(v)
        }
        for h in helpers {
            for (i, v) in h
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            {
                out[i] = Some(v)
            }
        }
    });
    out.into_iter()
        .map(|v| v.expect("every row decided"))
        .collect()
}
pub fn relevant(raw: &Value, opts: &Value) -> Result<Vec<Value>, String> {
    if truthy(raw) && !raw.is_array() {
        return Err("rawItems must be an array".into());
    }
    check_row_result_boundary(raw, opts)?;
    let ids: Vec<String> = (0..arr(raw).len()).map(|i| i.to_string()).collect();
    Ok(keep_projections(raw, &ids, opts)?
        .into_iter()
        .map(|p| p.item)
        .collect())
}
