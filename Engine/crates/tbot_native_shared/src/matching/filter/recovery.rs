use super::super::{
    evidence,
    grammar::{cap, rx, test},
    lexical::{episode_marker, phrase, query_tokens, scene, wrappers},
    normalize_words,
    policy::{strings, wanted},
    text,
};
use super::alias_names;
use serde_json::Value;

fn one_letter_apart(a: &str, b: &str) -> bool {
    if !a.chars().all(char::is_alphabetic) || !b.chars().all(char::is_alphabetic) {
        return false;
    }
    let (mut left, mut right) = (a.chars(), b.chars());
    loop {
        let (x, y) = (left.next(), right.next());
        if x != y {
            let (tail_a, tail_b) = (left.as_str(), right.as_str());
            return tail_a == tail_b
                || x.is_some_and(|c| tail_b.strip_prefix(c) == Some(tail_a))
                || y.is_some_and(|c| tail_a.strip_prefix(c) == Some(tail_b));
        }
        if x.is_none() {
            return false;
        }
    }
}

fn recovery_words(value: &str) -> Vec<String> {
    use unicode_normalization::UnicodeNormalization;

    let repaired;
    let value = if value.contains("â€‹") {
        repaired = value.replace("â€‹", " ");
        &repaired
    } else {
        value
    };
    let folded = value
        .nfkd()
        .filter(|c| {
            !matches!(
                *c,
                '\u{0300}'..='\u{036f}' | '\'' | '’' | '‘' | 'ʼ' | '\u{60}' | '´'
            )
        })
        .flat_map(char::to_lowercase)
        .collect::<String>();

    let mut words = Vec::new();
    for word in folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
    {
        let mut start = 0;
        if !word.is_ascii() && word.bytes().any(|b| b.is_ascii_digit()) {
            let han = |c| matches!(c, '\u{4e00}'..='\u{9fff}');
            let mut last = ' ';
            for (i, c) in word.char_indices() {
                if (han(last) && c.is_ascii_digit()) || (last.is_ascii_digit() && han(c)) {
                    words.push(word[start..i].to_owned());
                    start = i;
                }
                last = c;
            }
        }
        words.push(word[start..].to_owned());
    }
    words
}

fn revised_edition(name: &str, release: &[String]) -> bool {
    if !name.contains('.') || !name.bytes().any(|c| c.is_ascii_digit()) {
        return false;
    }
    let Some(version) = rx(r"\b(\d{1,2})\.(\d)\b", false)
        .captures(name)
        .expect("version")
    else {
        return false;
    };
    let m = version.get(0).unwrap();
    let head = recovery_words(&name[..m.start()]);
    let tail = recovery_words(&name[m.end()..]);
    if head.concat().len() < 4 || tail.len() < 2 || tail.concat().len() < 7 {
        return false;
    }
    let same_version = |words: &[String]| {
        words.len() >= 2
            && words[0] == version[1]
            && words[1].starts_with(&version[2])
            && words[1].len() <= 2
            && words[1].bytes().all(|b| b.is_ascii_digit())
    };
    for (i, words) in release.windows(head.len()).enumerate() {
        if words != head {
            continue;
        }
        let rest = &release[i + head.len()..];
        if rest.starts_with(&tail) && same_version(&rest[tail.len()..]) {
            return true;
        }

        for gap in 0..=2.min(rest.len()) {
            if same_version(&rest[gap..]) && rest[gap + 2..].starts_with(&tail) {
                return true;
            }
            if !rest
                .get(gap)
                .is_some_and(|s| s.chars().all(char::is_alphabetic))
            {
                break;
            }
        }
    }
    false
}

fn damaged_accent(name: &str, words: &[String], year: &str) -> bool {
    if name.is_ascii() || name.chars().count() < 6 {
        return false;
    }
    let Some((at, accent)) = name.char_indices().find(|(_, c)| !c.is_ascii()) else {
        return false;
    };
    let left = &name[..at];
    let right = &name[at + accent.len_utf8()..];
    if left.len() < 2
        || right.len() < 2
        || !accent.is_alphabetic()
        || !left
            .bytes()
            .chain(right.bytes())
            .all(|b| b.is_ascii_alphabetic())
    {
        return false;
    }
    let (left, right) = (left.to_ascii_lowercase(), right.to_ascii_lowercase());
    let dated = words.last().is_some_and(|s| s == year);
    let end = words.len() - usize::from(dated);
    if end == 0 {
        return false;
    }
    if words[end - 1] == format!("{left}{right}") {
        return true;
    }
    dated
        && (2..=end.min(4)).any(|n| {
            let joined = words[end - n..end].concat();
            joined
                .strip_prefix(&left)
                .and_then(|s| s.strip_suffix(&right))
                .is_some_and(|gap| gap.len() <= 2 && gap.bytes().all(|b| b.is_ascii_alphabetic()))
        })
}

fn initialled_name(name: &str, words: &[String]) -> bool {
    let n = name.chars().count();
    if !(4..=16).contains(&n) || !name.chars().all(|c| matches!(c, '一'..='鿿')) {
        return false;
    }
    words.windows(n).any(|window| {
        let initials_first = window[0].is_ascii();
        window
            .iter()
            .zip(name.chars())
            .enumerate()
            .all(|(i, (word, c))| {
                if (i % 2 == 0) == initials_first {
                    word.len() == 1 && word.as_bytes()[0].is_ascii_alphabetic()
                } else {
                    word.chars().eq([c])
                }
            })
    })
}

fn paired_show(title: &str, words: &[String], first_end: usize) -> Option<Vec<String>> {
    let mut tail = words.get(first_end..)?;
    let joined;
    if !tail.first().is_some_and(|s| s == "and") && title.contains(['&', '+']) {
        joined = recovery_words(&title.replace(['&', '+'], " and "));
        let (at, len) = episode_marker(&joined)?;
        tail = &joined[at + len..];
    }
    if tail.first()? != "and" {
        return None;
    }
    let rest = &tail[1..];
    let (end, _) = episode_marker(rest)?;
    (end > 0).then(|| rest[..end].to_vec())
}

fn episode_pack(title: &str) -> Option<(&str, &str)> {
    if !title.contains(['-', '~', '–']) {
        return None;
    }
    let found = rx(
        r"(?:^|[^a-z0-9])(?:s\d{1,3}[. _-]*e|\d{1,2}x)([0-9]{1,3})\s*[-~–]\s*e?([0-9]{1,3})(?![a-z0-9]|\.[01](?!\d))",
        true,
    ).captures(title).ok()??;
    let start = found[1].parse::<u32>().ok()?;
    let end = found[2].parse::<u32>().ok()?;
    let range = found.get(0)?;
    (end > start && end - start <= 100)
        .then(|| (&title[..range.start()], title[range.end()..].trim_start()))
}

fn pack_alias(title: &str) -> Option<Vec<String>> {
    let tail = episode_pack(title)?.1.strip_prefix('(')?;
    let (name, _) = tail.split_once(')')?;
    Some(recovery_words(name))
}

fn tagged_alias(title: &str, tail: &[String]) -> Option<Vec<String>> {
    let (prefix, alias) = title.trim_end().strip_suffix(']')?.rsplit_once('[')?;
    let (_, quality) = prefix.trim_end().strip_suffix(']')?.rsplit_once('[')?;
    if quality.contains(']')
        || alias.contains(']')
        || !test(r"\b(?:480p|576p|720p|1080[pi]|2160p|4k)\b", quality, true)
    {
        return None;
    }
    let name = tail.strip_prefix(recovery_words(quality).as_slice())?;
    if name.len() < 2
        || name.iter().map(|s| s.chars().count()).sum::<usize>() < 8
        || name
            .iter()
            .any(|s| matches!(s.as_str(), "audio" | "subs" | "subtitles" | "dubbed"))
    {
        return None;
    }
    let alias = recovery_words(alias);
    (alias == name).then_some(alias)
}

fn language_tag(word: &str) -> bool {
    matches!(
        word,
        "eng"
            | "ita"
            | "ger"
            | "deu"
            | "fre"
            | "fra"
            | "spa"
            | "esp"
            | "rus"
            | "por"
            | "pol"
            | "jpn"
            | "kor"
            | "chs"
            | "cht"
            | "chi"
            | "zho"
            | "ara"
            | "hin"
            | "swe"
            | "nld"
    )
}

pub(super) fn recovery_title(title: &str, opts: &Value) -> bool {
    let pick = evidence::identity(opts);
    let prefix = super::super::mojibake::truncated_prefix(title);
    let mut release = recovery_words(prefix.as_deref().unwrap_or(title));
    let year = wanted(opts);
    let dated = !year.is_empty() && release.contains(&year);
    let mut episode = false;
    let mut paired = None;
    let mut translated_alias = None;
    if pick["mediaType"] == "tv" {
        if let Some((at, len)) = episode_marker(&release).filter(|(at, _)| *at > 0) {
            episode = true;
            paired = paired_show(title, &release, at + len);
            if title.contains('(') {
                translated_alias = pack_alias(title);
            }
            if translated_alias.is_none() {
                translated_alias = tagged_alias(title, &release[at + len..]);
            }
            release.truncate(at);
        }
    }
    let with_year = !year.is_empty() && release.contains(&year);
    let season_at = if episode {
        Some(release.len())
    } else if pick["mediaType"] == "tv" {
        release
            .iter()
            .position(|s| s.starts_with('s') && test(r"^(?:s\d{1,3}|seasons?)$", s, false))
    } else {
        None
    };
    let matches = |name: &[String]| {
        let length = name.iter().map(|s| s.chars().count()).sum::<usize>();
        if length >= 2
            && (paired.as_deref() == Some(name) || translated_alias.as_deref() == Some(name))
        {
            return true;
        }
        if name.is_empty() || name.len() > release.len() {
            return false;
        }
        if length < 4 {
            return length >= 2
                && name
                    .iter()
                    .any(|s| s.chars().any(|c| matches!(c, '\u{4e00}'..='\u{9fff}')))
                && phrase(&release, name);
        }
        let han = name.len() == 1
            && !name[0].is_ascii()
            && name[0].chars().all(|c| matches!(c, '一'..='鿿'));
        if han && with_year && initialled_name(&name[0], &release) {
            return true;
        }
        release.windows(name.len()).enumerate().any(|(at, window)| {
            let before_season = season_at == Some(at + name.len());
            let mut edit = (length >= 7 && (name.len() > 1 || with_year || before_season))
                || (han && length >= 5 && before_season);
            for (i, (a, b)) in window.iter().zip(name).enumerate() {
                if a == b {
                    continue;
                }
                if i + 1 == name.len() {
                    if let Some(tag) = a.strip_prefix(b.as_str()) {
                        if pick["mediaType"] == "movie" && length >= 7 {
                            if with_year && language_tag(tag) {
                                continue;
                            }
                            if tag == "s"
                                && name.len() == 1
                                && at > 0
                                && matches!(release[at - 1].as_str(), "les" | "los" | "las")
                            {
                                let next = release.get(at + 1);
                                let dated_title = next
                                    .is_some_and(|s| matches!(s.parse::<u16>(), Ok(1900..=2099)));
                                if (at == 1 && next.is_none_or(|s| scene(s) || s == "with"))
                                    || (dated_title && (at == 1 || title.contains(" - ")))
                                {
                                    continue;
                                }
                            }
                        }
                        if tag == year
                            || matches!(
                                tag,
                                "480p" | "576p" | "720p" | "1080i" | "1080p" | "2160p" | "4k"
                            )
                        {
                            continue;
                        }
                    }
                }
                if !edit || !one_letter_apart(a, b) {
                    return false;
                }
                edit = false;
            }
            true
        })
    };
    for value in [
        &pick["title"],
        &pick["canonicalTitle"],
        &opts["translation"]["translated"],
    ] {
        if let Some(name) = value.as_str() {
            if matches(&recovery_words(name)) {
                return true;
            }
        }
    }
    let aliases = alias_names(&pick["aliases"]);
    let names = aliases.recovery.get_or_init(|| {
        aliases
            .each
            .iter()
            .map(|(s, _, _)| recovery_words(s))
            .collect()
    });
    if names.iter().any(|tokens| matches(tokens)) {
        return true;
    }

    let Some(title_name) = pick["title"].as_str() else {
        return false;
    };
    if episode && damaged_accent(title_name, &release, &year) {
        return true;
    }
    if pick["mediaType"] == "movie" && revised_edition(title_name, &release) {
        return true;
    }
    let requested = recovery_words(title_name);

    if episode
        && dated
        && requested.len() == 1
        && requested[0].chars().count() >= 6
        && release.iter().any(|s| {
            s.strip_prefix(&requested[0])
                .is_some_and(|tail| !tail.is_empty() && tail.chars().all(char::is_alphabetic))
        })
    {
        return true;
    }

    // Matching year or episode metadata alone never establishes title identity.
    false
}

pub(super) fn shortened_article(title: &str, opts: &Value) -> bool {
    let Some(short) = opts["_shortenedArticle"].as_str() else {
        return false;
    };
    let words = normalize_words(title);
    words.iter().any(|word| word == short)
        && !phrase(
            &words,
            &query_tokens(&text(&evidence::identity(opts)["title"])),
        )
}

// "Her Secret" and "Get It" are different titles even when their year agrees.
// Only apply this guard on the speculative recovery path. A verified alternate
// name or a bilingual match already has a stronger path through diagnose().
pub(super) fn ambiguous_fragment(title: &str, opts: &Value) -> bool {
    let pick = evidence::identity(opts);
    let words = normalize_words(&wrappers(title));
    let Some(at) = words
        .iter()
        .position(|s| matches!(s.parse::<u16>(), Ok(1900..=2099)))
    else {
        return false;
    };
    let tokens = &words[..at];
    let name = query_tokens(&text(&pick["title"]));
    let shortened = shortened_article(title, opts);
    let key = if shortened {
        opts["_shortenedArticle"].as_str().unwrap()
    } else if name.len() == 1 {
        &name[0]
    } else {
        return false;
    };
    if !key.is_ascii() || !tokens.iter().any(|s| s == key) {
        return false;
    }
    if pick["mediaType"] == "tv" {
        if evidence::has_episodes(&Value::String(title.to_owned())) || wanted(opts) == words[at] {
            return false;
        }
    } else if pick["mediaType"] != "movie" || (!shortened && key.len() > 3) {
        return false;
    }
    if tokens.iter().any(|s| {
        !s.is_ascii()
            || matches!(
                s.as_str(),
                "aka"
                    | "also"
                    | "edition"
                    | "version"
                    | "presents"
                    | "directors"
                    | "extended"
                    | "remastered"
                    | "uncut"
                    | "cut"
            )
    }) {
        return false;
    }
    tokens.iter().any(|s| {
        s != key
            && !scene(s)
            && !matches!(
                s.as_str(),
                "disney" | "pixar" | "marvel" | "dreamworks" | "netflix" | "imax"
            )
    })
}

pub(super) fn short_title_prefix(title: &str, opts: &Value) -> bool {
    let pick = evidence::identity(opts);
    if pick["mediaType"] != "movie" {
        return false;
    }
    let name = pick["title"].as_str().unwrap_or("").trim();
    if name.is_empty()
        || !name.bytes().all(|c| c.is_ascii_alphanumeric())
        || (name.len() > 3 && !name.bytes().all(|c| c.is_ascii_digit()))
    {
        return false;
    }
    let Some(parts) = cap(
        r"^\s*([a-z0-9]+)((?:[ ._]+[a-z]+){2,})[ ._]+(?:19|20)\d{2}\b",
        title,
        true,
    ) else {
        return false;
    };
    parts[1].eq_ignore_ascii_case(name)
        && !test(
            r"\b(?:aka|cut|edition|version|remaster(?:ed)?|dubbed|subbed|uncut|extended|directors?)\b",
            &parts[2],
            true,
        )
}

pub(super) fn longer_series_name(title: &str, diagnosis: &Value, opts: &Value) -> bool {
    let pick = evidence::identity(opts);
    if pick["mediaType"] != "tv" {
        return false;
    }
    let extra = strings(&diagnosis["extraLatin"]);
    if extra.len() < 2 {
        return false;
    }
    let words = normalize_words(&wrappers(title));
    let Some((at, _)) = episode_marker(&words) else {
        return false;
    };
    let name = query_tokens(&text(&pick["title"]));
    let Some(rest) = words[..at].strip_prefix(name.as_slice()) else {
        return false;
    };
    if name.is_empty() || !(2..=3).contains(&rest.len()) {
        return false;
    }

    if let Some((head, tail)) = episode_pack(title) {
        if head.contains(" - ") || rest.iter().all(|w| w == &rest[0]) {
            return false;
        }
        let tags = recovery_words(tail);
        let mut languages = tags.iter().filter(|s| language_tag(s));
        if let Some(first) = languages.next() {
            let article = match first.as_str() {
                "ita" => matches!(rest[0].as_str(), "il" | "lo" | "la" | "gli" | "le"),
                "fre" | "fra" => matches!(rest[0].as_str(), "le" | "la" | "les"),
                "spa" | "esp" => matches!(rest[0].as_str(), "el" | "la" | "los" | "las"),
                "ger" | "deu" => matches!(rest[0].as_str(), "der" | "die" | "das"),
                _ => false,
            };
            if article || languages.any(|s| s != first) {
                return false;
            }
        }
    }

    !rest.iter().any(|s| {
        matches!(
            s.as_str(),
            "by" | "with" | "hosted" | "presented" | "featuring"
        )
    }) && rest.iter().all(|s| extra.contains(s))
}
