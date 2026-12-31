use super::{grammar::*, normalize_words, tables::*, trim};
use unicode_normalization::UnicodeNormalization;
pub fn scene(s: &str) -> bool {
    static SCENE: std::sync::OnceLock<std::sync::Arc<fancy_regex::Regex>> =
        std::sync::OnceLock::new();
    SCENE
        .get_or_init(|| rx(SCENE_TOKEN, true))
        .is_match(s)
        .expect("matching regex")
}
fn release_tag(s: &str) -> bool {
    static TAG: std::sync::OnceLock<std::sync::Arc<fancy_regex::Regex>> =
        std::sync::OnceLock::new();
    TAG.get_or_init(||rx(&format!(r"^(?:{LANGUAGES}|anime|full(?:dvd[59r]?|bd)|pal|vcd|svcd|rmvb|rip|sub|featurettes?|wdl|tv|dvb|klaxxon|xvid\d{{2,3}}|dvd[59]rip|vhs(?:rip)?|ws|nor|dk|fin|suomi|\d{{3,4}}i|4kav1|blurayrip|dubbed|dub|subbed|subs|bd|dl|hq|ita|vostfr|vost|swesub|dublado|legendado|multisub|nl|deutsch|uncutt|vff|vfq|esp|spa|ger|deu|fre|fra|nld|pol|hun|cze|swe|heb|ara|tur|gre|\d{{1,2}}x\d{{2,3}})$"),false)).is_match(s).expect("matching regex")
}
fn language_word(s: &str) -> bool {
    static WORD: std::sync::OnceLock<std::sync::Arc<fancy_regex::Regex>> =
        std::sync::OnceLock::new();
    WORD.get_or_init(|| {
        rx(
            &format!(r"^(?:{LANGUAGES}|anime|english|chinese|us|uk|aus)$"),
            false,
        )
    })
    .is_match(s)
    .expect("matching regex")
}
pub fn generic(s: &str) -> bool {
    GENERIC_WORDS.contains(&s)
}
pub fn unique(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for s in values {
        let s = trim(&s).to_owned();
        if !s.is_empty() && !out.contains(&s) {
            out.push(s)
        }
    }
    out
}
pub fn query_tokens(s: &str) -> Vec<String> {
    super::cache::strings("query_tokens", s, || {
        normalize_words(&sub(
            r"\s+part\s+(?:one|1|i)$",
            &sub(r"\s*\((?:19|20)\d{2}\)\s*$", s, "", false),
            "",
            true,
        ))
    })
}
pub fn cjk(s: &str) -> Vec<String> {
    super::cache::strings("cjk", s, || matches(r"[\u4e00-\u9fff]+", s, false))
}
pub fn significant(q: &[String]) -> Vec<String> {
    if q.iter().all(|s| s.encode_utf16().count() == 1) {
        return q.to_vec();
    }
    let v: Vec<_> = q.iter().filter(|s| !generic(s)).cloned().collect();
    if v.is_empty() {
        q.to_vec()
    } else {
        v
    }
}
pub fn glued(q: &[String]) -> String {
    let sig = significant(q);
    let s = sig.join("");
    if sig.len() >= 2
        && (s.encode_utf16().count() >= 7
            || (sig.iter().any(|s| s.encode_utf16().count() == 1) && s.encode_utf16().count() >= 3))
    {
        s
    } else {
        String::new()
    }
}
pub fn phrase(w: &[String], q: &[String]) -> bool {
    !q.is_empty() && w.windows(q.len()).any(|s| s == q)
}
pub fn joined(w: &[String], q: &[String]) -> bool {
    if q.len() < 2 {
        return false;
    }
    let target = q.concat();
    if target.chars().count() < 4 {
        return false;
    }
    for i in 0..w.len() {
        let mut acc = String::new();
        for t in &w[i..] {
            acc.push_str(t);
            if acc == target {
                return true;
            }
            if !target.starts_with(acc.as_str()) {
                break;
            }
        }
    }
    false
}
pub fn brand(w: &[String]) -> usize {
    BRAND_PREFIXES
        .iter()
        .filter_map(|b| {
            let n = b.split(' ').count();
            (n < w.len() && b.split(' ').zip(w).all(|(x, y)| x == y.as_str())).then_some(n)
        })
        .max()
        .unwrap_or(0)
}
pub fn parse_years(s: &str) -> Vec<String> {
    super::cache::strings("parse_years", s, || {
        let s = sub(r"(\[\p{L}{2,30})((?:19|20)\d{2})\]", s, "${1} ${2}]", false);
        matches(
            r"\b(?:19|20)\d{2}\b",
            &sub(
                r"\b\d+(?:\.\d+)?\s*(?:g|gb|m|mb|t|tb|gib|mib|tib)\s*-\s*\d{4}\b",
                &one(
                    r"(\d{3,4}p\b.*[a-z])_(?:19|20)\d{2}((?:\.[a-z0-9]{2,4})?)$",
                    &s,
                    "${1}${2}",
                    true,
                )
                .replace(['.', '_'], " "),
                " ",
                true,
            ),
            false,
        )
    })
}
pub fn paths(s: &str) -> Vec<String> {
    super::cache::strings("paths", s, || {
        let mut s = trim(s).nfkc().collect::<String>();
        if test(r"^(?:/|[a-z]:[\\/])|\\", &s, true) {
            s = sub(r"[\\/]+", &s, " / ", false)
        }
        split(r"\s+/\s+", trim(&s), false)
            .into_iter()
            .map(|s| trim(&s).to_owned())
            .filter(|s| !s.is_empty())
            .collect()
    })
}
pub fn skip_path(s: &str) -> bool {
    test(
        r"^(?:bdmv|stream|backup|certificate|auxdata|clipinf|playlist|disc[_-]?\d+|index(?:\.bdmv)?)$",
        s,
        true,
    ) || test(r"^\d+\.(?:m2ts|mpls|bdmv|iso)$", s, true)
}
pub fn quality(block: &str) -> bool {
    let s = sub(r"^[\[【]|[\]】]$", block, "", false);
    let s = trim(&s);
    if test(r"^\d{2,4}(?:[._ -]\d{4})?$", s, false) {
        return false;
    }
    if test(r"\bwww\.|\.(?:com|net|org|cc|tv|info)\b", s, true)
        || test(
            r"(?:1080p|2160p|720p|480p|bluray|web[-.]?dl|webrip|remux|hdr|dts|truehd|atmos|hevc|x264|x265|\.srt|tgx|\d+(?:\.\d+)?\s*(?:gb|mb|g)\b|diy|字幕|原盘|中字|双语|杜比视界|全景声|双字|精校)",
            s,
            true,
        )
        || test(
            r"^[\u4e00-\u9fff]{2,6}(?:熊|组|堂|坊|字幕|压制|联盟)$",
            s,
            false,
        )
    {
        return true;
    }
    if test(r"[\u4e00-\u9fff]", s, false) {
        return false;
    }
    test(r"^[\w.@-]{2,24}$", s, true)
}
pub fn clean(s: &str) -> String {
    super::cache::text("clean", s, || compute_clean(s))
}
fn compute_clean(s: &str) -> String {
    let mut s = trim(s).nfkc().collect::<String>();
    s = sub(
        r"[\[(][. _-]*(?:BBC(?:[1-4]|[. _-]+(?:One|Two|Three|Four))?|ITV[1-4]?|PBS|Channel[. _-]+4)[. _-]*[\])]",
        &s,
        " ",
        true,
    );
    for pat in [r"【[^】]*】", r"\[[^\]]*\]"] {
        let mut out = String::new();
        let mut at = 0;
        for m in rx(pat, false).find_iter(&s) {
            let m = m.expect("bracket");
            let block = m.as_str();
            let inner = block
                .chars()
                .skip(1)
                .take(block.chars().count() - 2)
                .collect::<String>()
                .to_lowercase();
            let prefix = &s[..m.start()];
            let inline = (test(r"^[a-z][a-z -]{2,30}$", &inner, false)
                || (test(r"^[a-z][a-z ._-]{2,60}$", &inner, false)
                    && normalize_words(&inner).len() >= 2
                    && !normalize_words(&inner).iter().any(|w| scene(w))))
                && m.start() > 0
                && test("[a-z]", prefix, true)
                && !normalize_words(prefix).iter().any(|w| scene(w))
                && !BRACKET_GROUPS.contains(&inner.as_str())
                && !EDITION_BRACKETS.contains(&inner.as_str());
            out.push_str(&s[at..m.start()]);
            out.push_str(
                if !inline && quality(block) && !test(r"\b(?:19|20)\d{2}\b|\d{3,4}p\b", block, true)
                {
                    " "
                } else {
                    block
                },
            );
            at = m.end()
        }
        out.push_str(&s[at..]);
        s = out
    }
    for (p, to, i) in [
        (
            r"\((?:[A-Z][\p{L}.'-]*\s?){1,3},\s*((?:19|20)\d{2})\)",
            " ${1} ",
            false,
        ),
        (r"https?://\S+", " ", true),
        (r"\bwww\.[^\s]+", " ", true),
        (r"@@+", "", false),
        (r"@[^\s]+", " ", false),
        (r"[()（）【】《》「」『』]", " ", false),
        (r"\s+", " ", false),
    ] {
        s = sub(p, &s, to, i)
    }
    trim(&s).to_owned()
}
pub fn leaf(s: &str) -> String {
    let p = paths(s);
    clean(p.last().map(String::as_str).unwrap_or(s))
}
pub fn surfaces(s: &str) -> Vec<String> {
    let p = paths(s);
    let p = if p.is_empty() {
        vec![trim(s).to_owned()]
    } else {
        p.into_iter().rev().collect()
    };
    let mut out: Vec<String> = Vec::new();
    for p in p {
        let s = clean(&p);
        if !s.is_empty()
            && !skip_path(&s)
            && !out.iter().any(|t| t.to_lowercase() == s.to_lowercase())
        {
            out.push(s)
        }
    }
    out
}
const TLDS:&str="(?:com|net|org|me|cc|to|tv|pl|cz|de|ru|cn|ink|vip|icu|la|info|io|ac|am|sx|se|is|ws|tax|condos|club|site|online|pro|xyz|mobi|asia|(?:co|com|org|net)\\.[a-z]{2})";
const SPACE_TLDS:&str="(?:com|net|org|xyz|info|cc|pl|cz|ru|cn|buzz|gs|vip|icu|top|site|club|online|mobi|asia|biz|lol)";
pub fn wrappers(input: &str) -> String {
    super::cache::text("wrappers", input, || compute_wrappers(input))
}
fn compute_wrappers(input: &str) -> String {
    let mut s = input.to_owned();
    let domain = format!(r"(?:www\.)?[\w-]+\.{}\b", TLDS);
    let spaced = format!(r"^(?:www[\s.]+)?[\w-]+[\s.]+{}$", SPACE_TLDS);
    while let Some(c) = cap(
        r"^\s*(?:[\[【({]([^\]】)}]{0,90})|([^\[\]【】(){}]{1,40}))[\]】)}]\s*",
        &s,
        false,
    ) {
        let v = trim(if c[1].is_empty() { &c[2] } else { &c[1] });
        if test("[一-鿿]", v, false)
            || !(test(&domain, v, true)
                || test(&spaced, v, true)
                || BRACKET_GROUPS.contains(&v.to_lowercase().as_str())
                || test(
                    r"^[\w.-]+\s+(?:pl|cz|sk|hu|ro|bg|gr|tr|il|lt|lv|ee|hr|rs|ua|by|pt|br|ar|cl|mx|pe|co|es|it|fr|de|at|ch|nl|be|se|no|dk|fi|ie|gb|uk|us|ca|au|nz|in|pk|vn|th|id|my|ph|jp|kr|cn|hk|tw|ru)$",
                    v,
                    true,
                ))
        {
            break;
        }
        s = s[c[0].len()..].to_owned()
    }
    s = one(
        &format!(r"^\s*www\s+[\w-]+\s+(?:{}|{})\s*[-–—]\s*", TLDS, SPACE_TLDS),
        &s,
        "",
        true,
    );
    s = one(
        &format!(r"^\s*[\w一-鿿-]+\s+{}\s*[-–—]\s*", SPACE_TLDS),
        &s,
        "",
        true,
    );
    s = one(
        &format!(
            r"^\s*(?:[\w-]+\s+){{0,2}}[\w-]*torrent[\w-]*\s+{}\s+",
            SPACE_TLDS
        ),
        &s,
        "",
        true,
    );
    s = one(r"\s*[-–—]?\s*\blostfilm(?:[\s.]+tv)?\s*$", &s, "", true);
    s = one(r"^\s*www\.[\w-]+(?:\.[\w-]+)*\s*[-–—]?\s*", &s, "", true);
    s = one(
        &format!(r"^\s*[\w-]+\.{}(?:\.[\w-]+)*\s+[-–—]\s+", TLDS),
        &s,
        "",
        true,
    );
    s = one(
        r"^\s*(?:uindex|themoviesboss|landr)\s+[-–—]\s+",
        &s,
        "",
        true,
    );
    s = one(r"^\s*(?:www\.)?[\w-]+\.[a-z]{2,6}\s*-+>\s*", &s, "", true);
    s = one(
        r"\.(?:mkv|mp4|avi|ts|mov|wmv|flv|rmvb|iso|m2ts|mpg|mpeg)$",
        &s,
        "",
        true,
    );
    s = one(
        &format!(r"^\s*(?:www\.)?[\w-]+\.{}\s*(?:_{{2,}}|\.{{3,}})\s*", TLDS),
        &s,
        "",
        true,
    );
    s = one(
        &format!(r"\s*(?:_{{2,}}|\.{{3,}})\s*(?:www\.)?[\w-]+\.{}\s*$", TLDS),
        &s,
        "",
        true,
    );
    s = one(
        &format!(
            r"\s+[-–—]\s+[\w-]+\.{}\b(?:\s*[\[(][^\])]*[\])])*\s*$",
            TLDS
        ),
        &s,
        "",
        true,
    );
    while let Some(c) = cap(r"\s*[\[【(]([^\]】)]{1,20})[\]】)]\s*$", &s, false) {
        let v = trim(&c[1]).to_lowercase();
        if EDITION_BRACKETS.contains(&v.as_str())
            || (!test(r"^[a-z][a-z0-9_]{1,14}$", &v, false) && !test(&domain, &v, true))
        {
            break;
        }
        s.truncate(s.len() - c[0].len())
    }
    while let Some(c) = cap(r"(?<=\S)-[A-Za-z][A-Za-z0-9]{1,14}$", &s, false) {
        let end = s.len() - c[0].len();
        if !normalize_words(&s[..end]).iter().any(|w| scene(w)) {
            break;
        }
        s.truncate(end)
    }
    s
}
pub fn extra_latin(s: &str, q: &[String]) -> Vec<String> {
    super::cache::strings(
        "extra_latin",
        &serde_json::to_string(&(s, q)).unwrap(),
        || compute_extra_latin(s, q),
    )
}
pub fn broadcaster_title(s: &str, q: &[String]) -> String {
    let wrapped = wrappers(s);
    let broadcast = one(
        r"^[. _-]*(?:BBC(?:[1-4]|[. _-]+(?:One|Two|Three|Four))?(?:[. _-]+(?:Comedy|Drama))?|ITV[1-4]?|PBS|Channel[. _-]+4)[. _-]+",
        &wrapped,
        "",
        true,
    );
    if !q.is_empty() && normalize_words(&broadcast).starts_with(q) {
        broadcast
    } else {
        wrapped
    }
}
pub fn tv_broadcaster_title(s: &str, q: &[String]) -> String {
    let body = broadcaster_title(s, q);
    if q.is_empty() || normalize_words(&body).starts_with(q) {
        return body;
    }
    let stripped = one(
        r"^[. _-]*(?:BBC[. _-]+HD|Ch(?:annel)?[. _-]?[45]|National[. _-]+Geographic|Nat[. _-]*Geo|NGC|NG|ABC|CBS|NBC|CNN|MSNBC|CNBC|Bloomberg|Fox[. _-]+News)[. _-]+",
        &body,
        "",
        true,
    );
    if normalize_words(&stripped).starts_with(q) {
        stripped
    } else {
        body
    }
}
fn compute_extra_latin(s: &str, q: &[String]) -> Vec<String> {
    let q: Vec<String> = q.iter().map(|s| s.to_lowercase()).collect();
    let glued = glued(&q);
    let body = broadcaster_title(s, &q);
    let mut s = sub(r"(?<!\p{L})by\p{Lu}[\p{L}\p{N}_-]*", &body, " ", false);
    if !q.iter().any(|w| w == "starring") {
        s = sub(
            r"\bstarring[. _-]+(?:[A-Z][\p{L}'-]+[. _-]+){1,5}(?=\(?(?:19|20)\d{2})",
            &s,
            " ",
            false,
        )
    }
    for (p, to) in [
        (
            r"\.\s+(?:drama|thriller|comedy|komedi|horror|action|adventure|romance)\.(?=\s*(?:19|20)\d{2})",
            " ",
        ),
        (r"\bpart[.\s_-]+(?:one|1|i)\b", " "),
        (r"\balternat(?:e|ive)[.\s_-]+endings?\b", " "),
        (r"\[\p{L}{2,30}((?:19|20)\d{2})\]", " ${1} "),
        (
            r"\b(?:stagione|saison|staffel|temporada|episodi|seizoen|s[aä]song|s[aeæ]son)[.\s_-]*\d+\b",
            " season ",
        ),
        (r"\bserie[.\s_-]+tv\b", " season "),
        (
            r"\b(?:all|complete)(?:[.\s_-]+(?:complete|the))?[.\s_-]+(?:seasons?|series|\d+[.\s_-]+(?:eps?|episodes?))\b",
            " season ",
        ),
        (r"\bhdtvrip\b", "hdtv"),
        (r"\bseries[.\s_-]+(?:one|two|three|\d+)\b", "season"),
        (
            r"\b(?:with[.\s_-]+)?(?:hardcoded|softcoded|embedded|burned[.\s_-]+in)[.\s_-]+(?:[a-z]+[.\s_-]+)?subtitles?\b",
            "subs",
        ),
        (r"\b(?:bd|tc)(?=\d{3,4}p)", " "),
        (r"\bs[.\s_-]+(\d{1,2})\b", "s${1}"),
        (r"\b(\d{1,2}x\d{2,3})(?=[a-z])", "${1} "),
        (r"(\d{3,4}p)", " ${1} "),
    ] {
        s = sub(p, &s, to, true)
    }
    for (p, words) in [
        (r"\boriginal[. _-]+version\b", vec!["original", "version"]),
        (r"\bversion[. _-]+originale\b", vec!["version", "originale"]),
        (r"\ben[. _-]+esp\b", vec!["en", "esp"]),
        (r"\bletterbox(?:ed)?\b", vec!["letterbox", "letterboxed"]),
    ] {
        if !q.iter().any(|w| words.contains(&w.as_str())) {
            s = sub(p, &s, " ", true)
        }
    }
    for (p, words) in [
        (r"\bhigh[. _-]+quality\b", vec!["high", "quality"]),
        (r"\btri[. _-]+audio\b", vec!["tri", "audio"]),
        (r"\bentire[. _-]+collection\b", vec!["entire", "collection"]),
    ] {
        if !q.iter().any(|w| words.contains(&w.as_str())) {
            s = sub(p, &s, " ", true)
        }
    }
    s = sub(r"\b(?:seasons?|series)(?=\d)", &s, "season ", true);
    s = sub(
        r"\b(?:first|second|third|fourth|fifth|sixth|seventh|eighth|ninth|tenth)[. _-]+season\b",
        &s,
        "season",
        true,
    );
    for pair in q.windows(2) {
        if !["en", "und", "et", "e", "y"]
            .iter()
            .any(|w| q.iter().any(|q| q == w))
        {
            let p = format!(
                r"(?<=\b{})[. _-]+(?:en|und|et|e|y)[. _-]+(?={}\b)",
                regex::escape(&pair[0]),
                regex::escape(&pair[1])
            );
            s = sub(&p, &s, " ", true)
        }
    }
    s = sub(
        r"\bdel[. _-]+\d{1,3}[. _-]+av[. _-]+\d{1,3}\b",
        &s,
        "episode",
        true,
    );
    s = sub(
        r"\b(?:all|complete)[. _-]+(?:BBC|ITV)[. _-]+(?:series|show)\b",
        &s,
        "complete series",
        true,
    );
    if !q
        .iter()
        .any(|w| ["en", "eng", "de", "fr", "it", "es", "da", "no", "nl"].contains(&w.as_str()))
    {
        s = sub(
            r"\b(?:EN|ENG|DE|FR|IT|ES|DA|NO|NL)(?:[. _+-]+(?:EN|ENG|DE|FR|IT|ES|DA|NO|NL)){2,}\b",
            &s,
            "multi",
            false,
        )
    }
    let w = normalize_words(&s);
    let tag = |t: &String| (scene(t) || release_tag(t)) && !q.contains(t);
    let lead = |i: usize| {
        tag(&w[i])
            && (!language_word(&w[i])
                || (i > 0 && tag(&w[i - 1]))
                || w.get(i + 1).is_some_and(&tag))
    };
    let at = w.iter().position(|t| q.contains(t) && !generic(t));
    let mut start = 0;
    if let Some(at) = at {
        for (i, word) in w.iter().enumerate().take(at) {
            if scene(word) && !q.contains(word) && lead(i) {
                start = i + 1
            }
        }
        if start > 0
            && w.last().is_some_and(|t| q.contains(t))
            && w[..start]
                .iter()
                .any(|t| !tag(t) && !generic(t) && !t.chars().all(|c| c.is_ascii_digit()))
        {
            start = 0
        }
    }
    let digits = |i: usize| {
        w.get(i)
            .is_some_and(|t| t.chars().all(|c| c.is_ascii_digit()))
    };
    let mut b = start;
    while digits(b) {
        b += 1
    }
    let n = brand(&w[b..]);
    if n > 0 {
        let mut e = b + n;
        while digits(e) {
            e += 1
        }
        if w.get(e) == q.first() {
            start = e
        }
    }
    let pieces: Vec<String> = (0..q.len())
        .flat_map(|i| (i + 2..=q.len()).map(move |j| (i, j)))
        .map(|(i, j)| q[i..j].concat())
        .collect();
    let mut head = Vec::new();
    for (i, t) in w.iter().enumerate().skip(start) {
        if tag(t) {
            if at.is_some_and(|at| i < at) {
                if !lead(i) {
                    head.push(t.clone())
                }
                continue;
            }
            break;
        }
        head.push(t.clone())
    }
    head.into_iter()
        .filter(|t| {
            t.encode_utf16().count() > 1
                && !test(r"^bd\d+$", t, true)
                && test(r"^\p{Latin}[\p{Latin}\p{N}]*$", t, false)
                && !test(r"^(?:www|com|net|org|http|https|html|htm)$", t, true)
                && !generic(t)
                && !EDITION_WORDS.contains(&t.as_str())
                && !pieces.contains(t)
                && !q.contains(t)
                && (glued.is_empty() || t != &glued)
        })
        .collect()
}
pub fn leftover(s: &str, zh: &[String]) -> Vec<String> {
    if !s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) {
        return vec![];
    }
    super::cache::strings(
        "leftover",
        &serde_json::to_string(&(s, zh)).unwrap(),
        || compute_leftover(s, zh),
    )
}
fn compute_leftover(s: &str, zh: &[String]) -> Vec<String> {
    let mut blob = s.to_owned();
    let site = format!(r"[一-鿿]+[a-z0-9]+[\s.]+{}\b", SPACE_TLDS);
    for p in [
        r"更多[一-鿿]{0,6}访问",
        r"(?:首发于)?高清影视之家",
        site.as_str(),
    ] {
        blob = sub(p, &blob, "", true)
    }
    for (p, to) in [
        (r"[国粤英日法德意韩俄泰西葡阿印伊]+(?:语|文)?双语", "双语"),
        (
            r"[\u4e00-\u9fff]{2,14}(?:影视小组|字幕组|压制组|工作室)(?=\s*(?:\.[a-z0-9]+)?$)",
            "",
        ),
        (r"\b[A-Z]{2,8}[\u4e00-\u9fff]{2,8}\s*$", ""),
        (
            r"(?:第|全)?\s*[0-9０-９]+(?:\s*[-~到至]\s*[0-9０-９]+)*\s*季全?",
            "",
        ),
        (
            r"(?:第|全)?\s*[0-9０-９]+(?:\s*[,，、~～\-—到至]\s*[0-9０-９]+)*\s*[集話话]",
            "",
        ),
        (
            r"第\s*[0-9０-９]+(?:\s*[,，、~～\-—到至]\s*[0-9０-９]+)*\s*集",
            "",
        ),
        (
            r"全\s*[0-9０-９]+(?:\s*[,，、~～\-—到至]\s*[0-9０-９]+)*\s*集",
            "",
        ),
        (
            r"第\s*[0-9０-９一二三四五六七八九十百零两]+\s*[季部集]全?",
            "",
        ),
        (r"全\s*[0-9０-９一二三四五六七八九十百零两]+\s*[季部集]", ""),
        (r"第\s*[0-9０-９]+\s*集", ""),
        (r"[0-9０-９]+\s*季全", ""),
        (r"共\s*[0-9０-９]+\s*部", ""),
        (r"[^\u4e00-\u9fff]", ""),
    ] {
        blob = sub(p, &blob, to, false)
    }
    for s in zh {
        if !s.is_empty() {
            blob = blob.replace(s, "")
        }
    }
    blob = sub(
        r"第[一二三四五六七八九十百零两\d]+[季部集]",
        &blob,
        "",
        false,
    );
    blob = sub(
        r"全[一二三四五六七八九十百零两\d]+[季部集]",
        &blob,
        "",
        false,
    );
    static NOISE: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    let noise = NOISE.get_or_init(|| {
        let mut table = CJK_EDITION_NOISE.to_vec();
        table.sort_by_key(|s| std::cmp::Reverse(s.encode_utf16().count()));
        table
    });
    loop {
        let old = blob.clone();
        for &s in noise {
            if blob.is_empty() {
                return vec![];
            }
            if blob.contains(s) {
                blob = blob.replace(s, "");
            }
        }
        if blob.is_empty() || old == blob {
            break;
        }
    }
    if blob.is_empty() || test(r"^[上下中完]$|^(?:国产|国语|粤语|国配|粤配)$", &blob, false)
    {
        vec![]
    } else {
        vec![blob]
    }
}
pub fn different_cjk(leaf: &str, zh: &[String], en: bool) -> bool {
    if zh.is_empty() {
        return false;
    }
    let extra = leftover(leaf, zh).join("");
    if extra.is_empty()
        || test(
            r"(?:小组|字幕组|压制组|发布组|工作室|熊|堂|坊)$",
            &extra,
            false,
        )
    {
        return false;
    }
    let blob = sub("[港澳台版]", &extra, "", false);
    let alt = blob.chars().count() >= 2
        && zh.iter().any(|s| {
            s.chars()
                .collect::<Vec<_>>()
                .windows(2)
                .any(|w| blob.contains(&w.iter().collect::<String>()))
        });
    if zh.iter().any(|s| s.chars().count() > 1 && leaf.contains(s)) && alt {
        return false;
    }
    let parts = split("[+＋、]", leaf, false);
    if parts.len() >= 2 {
        let cp: Vec<_> = parts
            .iter()
            .map(|s| cjk(s).join(""))
            .filter(|s| s.chars().count() >= 2)
            .collect();
        if cp.len() >= 2
            && zh
                .iter()
                .any(|s| !s.is_empty() && cp.iter().any(|p| p.contains(s)))
        {
            return false;
        }
    }
    let subtitle = zh.iter().any(|s| {
        s.chars().count() > 1
            && test(
                &format!(r"{}\s*[：:·]\s*[\u4e00-\u9fff]", regex::escape(s)),
                leaf,
                false,
            )
            && !test(
                &format!(r"{}\s*[：:·]\s*(?:第|全)", regex::escape(s)),
                leaf,
                false,
            )
    });
    !(extra.chars().count() <= 2 && en && !subtitle)
}
pub fn english(leaf: &str, q: &[String]) -> bool {
    let sig = significant(q);
    if sig.is_empty() {
        return false;
    }
    let w = normalize_words(leaf);
    if phrase(&w, q) || phrase(&w, &sig) {
        return true;
    }
    let g = glued(q);
    if !g.is_empty() && w.contains(&g) {
        return true;
    }
    if joined(&w, q) || joined(&w, &sig) {
        return true;
    }
    if sig
        .iter()
        .all(|s| s.encode_utf16().count() == 1 || test(r"^\d+$", s, false))
    {
        return false;
    }
    sig.iter().all(|s| w.contains(s))
}
pub fn chinese(leaf: &str, zh: &[String]) -> bool {
    !zh.is_empty()
        && zh.iter().all(|s| {
            if s.chars().count() > 1 {
                leaf.contains(s)
            } else {
                test(
                    &format!(
                        r"(^|[^\u4e00-\u9fff]){}($|[^\u4e00-\u9fff])",
                        regex::escape(s)
                    ),
                    leaf,
                    false,
                )
            }
        })
}
pub fn locked(leaf: &str, q: &[String]) -> bool {
    let sig = significant(q);
    if sig.len() < 2 {
        return false;
    }
    let w = normalize_words(leaf);
    if phrase(&w, &sig) {
        return true;
    }
    let g = glued(q);
    if !g.is_empty() && w.contains(&g) {
        return true;
    }
    if joined(&w, q) || joined(&w, &sig) {
        return true;
    }
    for start in 0..w.len() {
        if w[start] != sig[0] {
            continue;
        }
        let mut i = 0;
        let mut ok = true;
        for t in &w[start..] {
            if i >= sig.len() {
                break;
            }
            if *t == sig[i] {
                i += 1;
                continue;
            }
            if generic(t) || scene(t) || sig.contains(t) {
                continue;
            }
            ok = false;
            break;
        }
        if ok && i == sig.len() {
            return true;
        }
    }
    false
}
pub fn alternate(leaf: &str, q: &[String], year: &str) -> bool {
    if year.is_empty() || q.is_empty() {
        return false;
    }
    let s = sub(
        r"(?:^|[\s._])[-–—]+(?=[\s._]|$)",
        &wrappers(leaf),
        " \u{1} ",
        false,
    );
    let s = sub(
        r"[\]】]",
        &sub(r"[\[【]", &s, " \u{2} ", false),
        " \u{3} ",
        false,
    );
    let w = normalize_words(&s);
    let mark = |t: &String| matches!(t.as_str(), "\u{1}" | "\u{2}" | "\u{3}");
    let Some(at) = w.windows(q.len()).position(|v| v == q) else {
        return false;
    };
    let end = at + q.len();
    let name: Vec<&String>;

    let after: &[String] = if at == 0 {
        if !matches!(w.get(end).map(String::as_str), Some("\u{1}" | "\u{2}")) {
            return false;
        }
        let rest = &w[end + 1..];
        let Some(stop) = rest.iter().position(|t| !mark(t) && scene(t)) else {
            return false;
        };
        name = rest[..stop].iter().filter(|t| !mark(t)).collect();
        &rest[stop..]
    } else {
        let sep = w[at - 1].as_str();
        if !matches!(sep, "\u{1}" | "\u{2}")
            || (sep == "\u{2}" && w.get(end).map(String::as_str) != Some("\u{3}"))
        {
            return false;
        }
        name = w[..at - 1].iter().collect();
        if name.iter().any(|t| mark(t) || scene(t)) {
            return false;
        }
        &w[end..]
    };
    !name.is_empty()
        && !name.iter().any(|t| {
            t.chars().any(|c| c.is_ascii_digit()) || matches!(t.as_str(), "the" | "of" | "and")
        })
        && after.iter().find(|t| !mark(t)).is_some_and(|t| t == year)
}
pub fn spinoff(leaf: &str, q: &[String], extra: &[String]) -> bool {
    let sig = significant(q);
    let w = normalize_words(&wrappers(leaf));
    let (Some(first), Some(last)) = (sig.first(), sig.last()) else {
        return false;
    };
    let Some(a) = w.iter().position(|t| t == first) else {
        return false;
    };
    let Some(b) = w[a..].iter().position(|t| t == last).map(|p| a + p) else {
        return false;
    };
    let rest = &w[b + 1..];
    let Some(mut mark) = rest.iter().position(|t| {
        test(
            r"^(?:s\d{1,2}(?:e\d{1,3})*|\d{1,2}x\d{2,3}|seasons?)$",
            t,
            false,
        )
    }) else {
        return false;
    };
    while mark > 0
        && test(
            r"^(?:first|second|third|fourth|fifth|sixth|seventh|eighth|ninth|tenth|final|last)$",
            &rest[mark - 1],
            false,
        )
    {
        mark -= 1
    }
    mark > 0
        && mark <= 3
        && rest[..mark].iter().all(|t| extra.contains(t) || generic(t))
        && rest[..mark].iter().any(|t| extra.contains(t))
}
pub fn episode_marker(words: &[String]) -> Option<(usize, usize)> {
    for (i, word) in words.iter().enumerate() {
        if test(
            r"^(?:s\d{1,3}e\d{1,4}|\d{1,2}x\d{2,3})(?:v\d+)?$",
            word,
            true,
        ) {
            return Some((i, 1));
        }
        if word.starts_with('s')
            && test(r"^s\d{1,3}$", word, false)
            && words
                .get(i + 1)
                .is_some_and(|s| test(r"^e\d{1,4}$", s, false))
        {
            return Some((i, 2));
        }
        if word == "season"
            && words.get(i + 2).is_some_and(|s| s == "episode")
            && [i + 1, i + 3].iter().all(|&n| {
                words
                    .get(n)
                    .is_some_and(|s| s.bytes().all(|c| c.is_ascii_digit()))
            })
        {
            return Some((i, 4));
        }
    }
    None
}

pub fn episode_only(leaf: &str, q: &[String]) -> bool {
    let w = normalize_words(leaf);
    let Some((at, len)) = episode_marker(&w) else {
        return false;
    };

    if at == 0 && w[len..].starts_with(q) {
        return false;
    }
    let sig = significant(q);
    !sig.is_empty()
        && !sig.iter().any(|s| w[..at].contains(s))
        && sig.iter().all(|s| w[at + len..].contains(s))
}
pub fn decode(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    rx(
        r"&(?:(quot|apos|amp|nbsp|lt|gt|ntilde)|#([0-9]{1,8})|#x([0-9a-f]{1,6}));",
        true,
    )
    .replace_all(s, |c: &fancy_regex::Captures<str>| {
        let named = c.get(1).map(|v| v.as_str()).unwrap_or("");
        let ch = match named.to_ascii_lowercase().as_str() {
            "quot" => Some('"'),
            "apos" => Some('\''),
            "amp" => Some('&'),
            "nbsp" => Some(' '),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "ntilde" => Some(if named.starts_with('N') { 'Ñ' } else { 'ñ' }),
            _ => {
                let n = if let Some(v) = c.get(2) {
                    v.as_str().parse::<u32>().ok()
                } else {
                    c.get(3)
                        .and_then(|v| u32::from_str_radix(v.as_str(), 16).ok())
                };
                n.and_then(char::from_u32).filter(|ch| !ch.is_control())
            }
        };
        ch.map(String::from).unwrap_or_else(|| c[0].to_owned())
    })
    .into_owned()
}
pub fn explicit_alternate(s: &str, q: &[String], year: &str) -> bool {
    if year.is_empty()
        || q.concat().chars().count() < 4
        || !q.iter().any(|w| w.chars().any(char::is_alphabetic))
    {
        return false;
    }
    let years = parse_years(s);
    if years.len() != 1 || years[0] != year {
        return false;
    }
    let parts = split(
        r"\b(?:aka|a\.k\.a\.?|also[. _-]+known[. _-]+as)\b\.?",
        &wrappers(s),
        true,
    );
    if parts.len() != 2 {
        return false;
    }
    for i in 0..2 {
        let w = normalize_words(&parts[i]);
        if !w.starts_with(q) {
            continue;
        }
        let tail = &w[q.len()..];
        if !tail.is_empty() && tail[0] != year && !scene(&tail[0]) && !release_tag(&tail[0]) {
            continue;
        }
        let other = normalize_words(&parts[1 - i]);
        let title: Vec<_> = other
            .iter()
            .take_while(|w| !scene(w) && !release_tag(w))
            .collect();
        if !title.is_empty()
            && title.len() <= 12
            && !title
                .iter()
                .any(|w| w.chars().any(|c| c.is_ascii_digit()) && !q.contains(w))
            && !other
                .iter()
                .any(|w| matches!(w.as_str(), "collection" | "trilogy" | "pack"))
        {
            return true;
        }
    }
    false
}
pub fn presented(s: &str, q: &[String], year: &str) -> bool {
    if significant(q).len() < 2 || q.concat().chars().count() < 8 || year.is_empty() {
        return false;
    }
    let ys = parse_years(s);
    if ys.len() != 1 || ys[0] != year {
        return false;
    }
    let w = normalize_words(&wrappers(s));
    let Some(at) = w.windows(q.len()).position(|v| v == q) else {
        return false;
    };
    if !(3..=7).contains(&at) || w.get(at + q.len()).map(String::as_str) != Some(year) {
        return false;
    }
    let prefix = &w[..at];
    matches!(prefix.last().map(String::as_str), Some("in" | "presents"))
        && prefix[..at - 1].iter().all(|w| {
            w.chars().all(char::is_alphabetic)
                && !scene(w)
                && !matches!(
                    w.as_str(),
                    "the" | "of" | "documentary" | "making" | "behind"
                )
        })
}
pub fn attributed(s: &str, q: &[String], year: &str, tv: bool) -> bool {
    if significant(q).len() < 2 || q.concat().chars().count() < 7 {
        return false;
    }
    let raw = wrappers(s);
    let Some(credit) = cap(
        r"^(?:[A-Z][\p{L}'-]*[. _-]+){1,2}[A-Z][\p{L}'-]*['’]s[. _-]+",
        &raw,
        false,
    ) else {
        return false;
    };
    let prefix = normalize_words(&credit[0]);
    let w = normalize_words(&raw);
    let at = prefix.len();
    if w.get(at..at + q.len()) != Some(q) {
        return false;
    }
    let tail = &w[at + q.len()..];
    if tail
        .first()
        .is_some_and(|w| !scene(w) && !release_tag(w) && !generic(w))
    {
        return false;
    }
    let ys = parse_years(s);
    let exact = !year.is_empty() && ys.len() == 1 && ys[0] == year;
    exact || (tv && super::evidence::has_episodes(&serde_json::json!(s)))
}
