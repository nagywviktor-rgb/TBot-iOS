macro_rules! re {
    ($p:expr) => {{
        static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        RE.get_or_init(|| regex::Regex::new($p).unwrap())
    }};
}
use std::collections::HashSet;
use std::sync::LazyLock as Lazy;

static STANDALONE_JUNK: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    [
        "4k",
        "8k",
        "3d",
        "2d",
        "uhd",
        "hd",
        "sd",
        "fhd",
        "qhd",
        "1080p",
        "2160p",
        "4320p",
        "720p",
        "480p",
        "360p",
        "576p",
        "bluray",
        "blu-ray",
        "blueray",
        "bdrip",
        "brrip",
        "bdremux",
        "bdmv",
        "bd25",
        "bd50",
        "bd66",
        "bd100",
        "webdl",
        "web-dl",
        "webrip",
        "web-rip",
        "web",
        "hdtv",
        "hdcam",
        "hdrip",
        "dvdrip",
        "dvdscr",
        "dvd",
        "r5",
        "cam",
        "scr",
        "telesync",
        "telecine",
        "hddvd",
        "vhsrip",
        "vodrip",
        "remux",
        "encode",
        "amzn",
        "nf",
        "hulu",
        "dsnp",
        "atvp",
        "pcok",
        "max",
        "sho",
        "crav",
        "pmtp",
        "stan",
        "bcore",
        "hevc",
        "x265",
        "x264",
        "h265",
        "h264",
        "avc",
        "mpeg2",
        "xvid",
        "divx",
        "av1",
        "vc1",
        "vp9",
        "hdr",
        "hdr10",
        "hdr10+",
        "hdrplus",
        "hlg",
        "dv",
        "dolbyvision",
        "dolby",
        "dovi",
        "dovihlg",
        "rgb",
        "sdr",
        "pq",
        "wcg",
        "dreamhdr",
        "dreamvision",
        "vision",
        "10bit",
        "8bit",
        "12bit",
        "hi10p",
        "atmos",
        "truehd",
        "dtshd",
        "dts-hd",
        "dtshdma",
        "dts",
        "ddp",
        "eac3",
        "ac3",
        "dd",
        "aac",
        "flac",
        "mp3",
        "opus",
        "pcm",
        "lpcm",
        "thd",
        "ma",
        "hdma",
        "5.1",
        "7.1",
        "2.0",
        "6ch",
        "8ch",
        "english",
        "eng",
        "french",
        "francais",
        "truefrench",
        "fre",
        "fra",
        "german",
        "ger",
        "deu",
        "dutch",
        "dut",
        "nld",
        "italian",
        "ita",
        "spanish",
        "spa",
        "castilian",
        "portuguese",
        "por",
        "pt",
        "ptbr",
        "russian",
        "rus",
        "chinese",
        "chi",
        "zho",
        "mandarin",
        "cantonese",
        "japanese",
        "jpn",
        "korean",
        "kor",
        "arabic",
        "ara",
        "polish",
        "pol",
        "czech",
        "cze",
        "ces",
        "hungarian",
        "hun",
        "romanian",
        "rum",
        "ron",
        "hebrew",
        "heb",
        "turkish",
        "tur",
        "thai",
        "tha",
        "vietnamese",
        "vie",
        "swedish",
        "swe",
        "norwegian",
        "nor",
        "danish",
        "dan",
        "finnish",
        "fin",
        "greek",
        "ell",
        "hindi",
        "hin",
        "indonesian",
        "ind",
        "malay",
        "msa",
        "multi",
        "dual",
        "dubbed",
        "subbed",
        "multisub",
        "multiaudio",
        "audio",
        "audios",
        "sub",
        "subs",
        "subbed",
        "dubbed",
        "proper",
        "repack",
        "real",
        "readnfo",
        "internal",
        "limited",
        "extended",
        "theatrical",
        "directors",
        "unrated",
        "retail",
        "scene",
        "complete",
        "pack",
        "pkg",
        "collection",
        "series",
        "season",
        "episode",
        "episodes",
        "avi",
        "mkv",
        "mp4",
        "iso",
        "ts",
        "m2ts",
        "mov",
        "wmv",
        "flv",
        "rmvb",
        "yts",
        "yify",
        "eztv",
        "rartv",
        "rarbg",
        "pdtv",
        "ettv",
        "torrentgalaxy",
        "uindex",
        "ruindex",
        "rutracker",
        "knaben",
        "solidtorrents",
        "bitsearch",
        "limetorrents",
        "4ksj",
        "fgt",
        "tigole",
        "qxr",
        "ctrlhd",
        "hallowed",
        "framestor",
        "hd4u",
        "hdcub",
        "dizzknee",
        "koshara",
        "eniahd",
        "pfa",
        "ys168",
        "1080pbd",
        "sgf",
        "swtyblz",
        "cojonudo",
        "djd",
        "don",
        "scenetime",
        "ntb",
        "ion10",
        "cmrg",
        "cmrg2",
        "ctx",
        "nhanc3",
        "nhanc",
        "d3g",
        "psa",
        "ift",
        "ggez",
        "dept",
        "jphd",
        "sparks",
        "geckos",
        "rovers",
        "sector7",
        "publichd",
        "refined",
        "cinefile",
        "terminal",
        "bluebird",
        "ethd",
        "joy",
        "whiterabbit",
        "cadaver",
        "evolve",
        "mixed",
        "ncor",
        "ncore",
        "nogrp",
        "lol",
        "fov",
        "afg",
        "rmteam",
        "mzabi",
        "deflate",
        "inflate",
        "kingdom",
        "fleet",
        "fum",
        "cdd",
        "amiable",
        "psychd",
        "shitbox",
        "drones",
        "evo",
        "tgx",
        "flux",
        "nova",
        "phoenix",
        "ember",
        "baws",
        "hone",
        "z0ne",
        "fhc",
        "rife",
        "vxt",
        "cm",
        "cm8",
        "bn",
        "rg",
        "galaxyrg",
        "galaxy",
        "hmax",
        "successfulcrab",
        "tbs",
        "fps",
        "monkee",
        "bia",
        "ntg",
        "ggwp",
        "syncopy",
        "tepes",
        "babygroot",
        "vyndros",
        "trollhd",
        "r4rbt",
        "iamable",
        "mkvcub",
        "lazycunts",
        "bhdstudio",
        "playbd",
        "pmedia",
        "w4nk3r",
        "sujaidr",
        "jorvik",
        "beqr",
        "tcode",
        "hiqve",
        "extdisk",
        "crimson",
        "cakes",
        "mkvdts720p",
        "bludv",
        "msd",
        "nzb",
        "ext",
        "integrum",
        "pignus",
        "smurf",
        "nbdy",
        "lama",
        "c1nem4",
        "mkvcage",
        "saintly",
        "galadriel",
        "mkvparadise",
        "mkvking",
        "mkvcinemas",
        "mkvtv",
        "kaizoku",
        "subsplease",
        "erairaws",
        "horriblesubs",
        "commie",
        "underwater",
        "coalgirls",
        "asenshi",
        "beatrice",
        "nyanpasu",
        "akihito",
        "judas",
        "tenrai",
        "nyaa",
        "ddp51",
        "ddp71",
        "ddp20",
        "dts51",
        "dts71",
        "aac51",
        "aac20",
        "truehd71",
        "truehd51",
        "ma51",
        "ma71",
        "hdma51",
        "hdma71",
    ]
    .into_iter()
    .collect()
});

static KEEP_SHORT: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    [
        "the", "and", "man", "one", "two", "iii", "ii", "iv", "of", "in", "a", "her", "his", "him",
        "us", "it", "up", "go", "we", "me", "my", "he", "she", "you", "are", "was", "out", "not",
        "all", "who", "how", "why", "yes", "no", "on", "at", "by", "to", "is", "as", "an", "or",
        "if", "do", "be", "we", "tv", "ok", "vs", "ex", "ai",
    ]
    .into_iter()
    .collect()
});

const CONNECTORS: [&str; 15] = [
    "the", "of", "and", "a", "an", "in", "on", "to", "at", "by", "or", "vs", "with", "for", "from",
];

fn js_split_ws(text: &str) -> Vec<&str> {
    text.split(super::super::js_whitespace)
        .filter(|w| !w.is_empty())
        .collect()
}

fn strip_punct(text: &str) -> String {
    re!(r#"[._+\-/:,;!@#%^&*()|\[\]{}：；""''`~?<>_]"#)
        .replace_all(text, " ")
        .into_owned()
}

fn is_tag_like(token: &str) -> bool {
    if !token.chars().any(char::is_alphanumeric) {
        return true;
    }
    token.bytes().any(|b| b.is_ascii_digit())
        || (token.is_ascii()
            && token.bytes().any(|b| b.is_ascii_uppercase())
            && !token.bytes().any(|b| b.is_ascii_lowercase()))
}

fn strip_release_tokens(input: &str) -> (String, Vec<String>, Vec<String>) {
    let working = re!(r"(?i)(?:[0-9]+(?:\.[0-9]+)?\s*(?:mb|gb|tb)(?-u:\b)|(?-u:\b)(?:19[0-9]{2}|20[0-9]{2}|s[0-9]+e[0-9]+|s[0-9]+|e[0-9]+|season\s*[0-9]+|episode\s*[0-9]+|1080p|2160p|4320p|720p|480p|360p|576p|8k|4k|uhd|fhd|qhd|hd|sd|bluray|blu[-.]ray|bdrip|brrip|bdremux|bdmv|bd25|bd50|bd66|bd100|web[-. ]?dl|webdl|web[-. ]?rip|webrip|hdtv|hdcam|hdrip|dvdrip|dvdscr|dvd|r5|scr|telesync|telecine|remux|hddvd|vhsrip|vodrip|amzn|nf|hulu|dsnp|atvp|pcok|crav|pmtp|bcore|uhdbluray|uhd[-.]?bluray|dv|dovi|dovihlg|hdr10\+?|hdr|hlg|sdr|rgb|dreamhdr|dreamvision|pq|wcg|hevc|x265|x264|h265|h264|avc|mpeg2|xvid|divx|av1|vc1|vp9|10bit|8bit|12bit|hi10p|atmos|truehd|dtshd|dts[-.]?hd|dts|ddp|eac3|ac3|aac|flac|mp3|opus|pcm|lpcm|thd|5\.1|7\.1|2\.0|6ch|8ch|readnfo|yts|eztv|rartv|fgt|4ksj|sgf|swtyblz|hdcub|dizzknee|koshara|eniahd|pfa|scenetime|ntb|ion10|cmrg|ctx|nhanc3|d3g|psa|ift|ggez|jphd|integrum|pignus|smurf|tgx|galaxyrg)(?-u:\b)).*")
        .replace(input, "")
        .into_owned();
    let working = strip_punct(&working);

    let mut tokens: Vec<String> = js_split_ws(&working)
        .into_iter()
        .map(str::to_string)
        .collect();
    let title_tokens = tokens.clone();
    while !tokens.is_empty() {
        let first = &tokens[0];
        if is_tag_like(first) && STANDALONE_JUNK.contains(first.to_lowercase().as_str()) {
            tokens.remove(0);
        } else if STANDALONE_JUNK.contains(tokens[tokens.len() - 1].to_lowercase().as_str()) {
            tokens.pop();
        } else {
            break;
        }
    }
    while let Some(last) = tokens.last() {
        let raw = last.as_str();
        let last = last.to_lowercase();
        let single = last.len() == 1 && last.chars().all(|c| c.is_ascii_alphanumeric());

        if is_tag_like(raw)
            && last.encode_utf16().count() <= 3
            && !KEEP_SHORT.contains(last.as_str())
            && !single
        {
            tokens.pop();
        } else {
            break;
        }
    }
    (working, tokens, title_tokens)
}

pub fn clean_title_for_poster_lookup(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }

    let mut s = re!(r"^[0-9]{1,4}\.\s*").replace(raw, "").into_owned();

    s = re!(r"(?i)(?-u:\b)([a-z0-9-]+\.)+(com|net|org|xyz|cc|ws|eu|co|info|tv|ys168|4ksj|1080pbd|pthdtv|rartv)(?-u:\b)").replace_all(&s, " ").into_owned();
    s = re!(r"(?i)(?-u:\b)(?:eztvx|torrentgalaxy)\.to(?-u:\b)")
        .replace_all(&s, " ")
        .into_owned();
    s = re!(r"\[.*?\]").replace_all(&s, " ").into_owned();
    s = re!(r"【.*?】").replace_all(&s, " ").into_owned();
    s = re!(r"\{.*?\}").replace_all(&s, " ").into_owned();
    s = re!(r"<.*?>").replace_all(&s, " ").into_owned();

    let no_cjk = re!(r"[\u{3000}-\u{9fff}\u{4e00}-\u{9fff}\u{3040}-\u{309f}\u{30a0}-\u{30ff}\u{ac00}-\u{d7af}\u{f900}-\u{faff}]").replace_all(&s, " ");
    let no_cjk = re!(r"[\u{0400}-\u{04ff}]")
        .replace_all(&no_cjk, " ")
        .into_owned();
    let (working, mut tokens, title_tokens) = if no_cjk != s {
        let candidate = strip_release_tokens(&no_cjk);
        let has_latin_title = if candidate.1.is_empty() {
            false
        } else if candidate
            .1
            .last()
            .is_some_and(|last| CONNECTORS.contains(&last.to_lowercase().as_str()))
        {
            candidate
                .2
                .iter()
                .any(|t| t.chars().any(char::is_alphabetic))
        } else {
            candidate
                .1
                .iter()
                .any(|t| t.chars().any(char::is_alphabetic))
        };
        if has_latin_title {
            candidate
        } else {
            strip_release_tokens(&s)
        }
    } else {
        strip_release_tokens(&s)
    };

    if tokens
        .last()
        .is_none_or(|last| CONNECTORS.contains(&last.to_lowercase().as_str()))
    {
        tokens = title_tokens;
    }
    let result = tokens.join(" ").to_lowercase();
    if !result.is_empty() {
        return result;
    }
    let fallback = strip_punct(&working)
        .trim_matches(super::super::js_whitespace)
        .to_lowercase();
    if !fallback.is_empty() {
        return fallback;
    }
    strip_punct(raw)
        .trim_matches(super::super::js_whitespace)
        .to_lowercase()
}

pub(super) fn is_standalone_junk(s: &str) -> bool {
    STANDALONE_JUNK.contains(s)
}
