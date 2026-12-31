use super::{
    grammar::{rx, sub, test},
    normalize_words, text, truthy,
};
use serde_json::{json, Value};
use unicode_normalization::UnicodeNormalization;
fn video_evidence(s: &str) -> bool {
    test(
        r"\b(?:xvid\d*|divx\d*|[hx][. ]?26[45]|avc|hevc|av1|vp9|\d{3,4}[pi]|blu[. -]?ray|dvd[. -]?rip|b[dr]rip|dvd[59r]?|vcd|svcd|hdrip|hdtv|dvb|web[. -]?(?:dl|rip))\b|\.(?:mkv|mp4|avi|m2ts|mov|iso|rmvb|mpg|mpeg)\b",
        s,
        true,
    )
}
fn feature_body(raw: &str) -> String {
    let body=rx(r"(?:\+\s*|\b(?:with|plus|and)[.\s_-]+|\binclud(?:es|ing)[.\s_-]+)(?:(?:dvd|bd)[.\s_-]+)?(?:samples?|trailers?|(featurettes?)|extras?|bonus(?:[.\s_-]+(?:features?|discs?|dvds?|cds?))?|special[.\s_-]+features?|deleted[.\s_-]+scenes?|behind[.\s_-]+the[.\s_-]+scenes|making[.\s_-]+of|on[.\s_-]+the[.\s_-]+set)\b(?:\s*\([^)]*\))?",true).replace_all(raw,|capture:&fancy_regex::Captures<'_,str>| {

        let attachment=&capture[0];
        if capture.get(1).is_some()&&(!video_evidence(raw)||test(r"\.(?:mp3|flac|wav|m4a|aac|ogg|opus)\s*$",raw,true)){attachment.to_owned()}else{" ".into()}
    }).into_owned();
    let body = if video_evidence(&body) || has_episodes(&json!(body)) {
        sub(r"\bsamples?[. _-]+included\b", &body, " ", true)
    } else {
        body
    };
    if !video_evidence(&body) {
        return body;
    }
    rx(r"(?:\+\s*|\b(?:with|plus|and)[.\s_-]+|\binclud(?:es|ing)[.\s_-]+)(?:[\p{L}][\p{L}'-]*[.\s_-]+){0,5}(?:soundtracks?|ost|original[.\s_-]+score)\b",true).replace_all(&body," ").into_owned()
}
pub fn identity(opts: &Value) -> &Value {
    static EMPTY: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    opts.get("_canonicalPick")
        .filter(|v| truthy(v))
        .or_else(|| opts.get("exactPickMeta").filter(|v| truthy(v)))
        .unwrap_or_else(|| EMPTY.get_or_init(|| json!({})))
}
pub fn tv_special_marker(s: &str) -> bool {
    let s = normalize_words(s).join(" ");
    if test(
        r"\bspecial (?:edition|features?|discs?|dvds?|bd|cut|version)\b",
        &s,
        true,
    ) {
        return false;
    }
    test(
        r"\b(?:(?:christmas|xmas|easter|halloween|holiday|festive|new years?)[ ]+specials?|special[ ]+(?:episodes?|christmas|xmas|easter|halloween)|special[ ]+(?:19|20)\d{2}|(?:19|20)\d{2}[ ]+special)\b",
        &s,
        true,
    )
}
pub fn content_text(input: &Value, opts: &Value) -> String {
    let mut raw: String = text(input).nfkc().collect();
    if let Some(m) = rx(
        r"(?<=\S)-[A-Za-z][A-Za-z0-9_-]{1,20}(?:\[[^\]]{1,20}\])?$",
        false,
    )
    .find(&raw)
    .expect("suffix")
    {
        if test(
            r"\b(?:\d{3,4}p|[xh]26[45]|hevc|xvid|divx|ac3|dvdrip|bluray|web[ .-]?dl)\b",
            &raw[..m.start()],
            true,
        ) {
            raw.truncate(m.start())
        }
    }
    let raw = sub(
        r"\bepisode[\s._-]+(?:i{1,3}|iv|vi{0,3}|ix)\b",
        &raw,
        " ",
        true,
    );
    let mut words = format!(" {} ", normalize_words(&raw).join(" "));
    super::filter::strip_names(&mut words, identity(opts), &opts["query"]);
    words
}
pub fn has_episodes(input: &Value) -> bool {
    let s: String = text(input).nfkc().collect::<String>().replace('_', " ");
    test(
        r"(?<![0-9])[0-9]{1,3}\s*季|(?:^|[^a-z0-9])s[.\s-]*\d{1,3}(?:[.\s-]*e[.\s-]*\d{1,4}(?:v\d+)?(?:[e-]\d{1,4})?|p\d+)?(?=$|[^a-z0-9])|(?:^|[^a-z0-9])(?:e|ep)[.\s-]*\d{1,4}(?:v\d+)?(?=$|[^a-z0-9])|(?:^|[^a-z0-9])\d{1,2}x\d{2,3}(?:v\d+)?(?=$|[^a-z0-9])|\b(?:seasons?|episodes?|stagione|saison|staffel|temporada|episodi|sezon|seizoen|s[aä]song|s[aeæ]son|series)[.\s-]*(?:\d{1,3}|one|two|three|four|five)\b|\b(?:complete|all)[.\s-]+(?:(?:the[.\s-]+)?(?:series|seasons?)|\d+[.\s-]+(?:eps?|episodes?))\b|\b(?:first|second|third|fourth|fifth)[.\s-]+season\b|(?:第|全)\s*[0-9一二三四五六七八九十百零两]+(?:\s*[,，、~～\-—到至]\s*[0-9一二三四五六七八九十百零两]+)*\s*[季集話话]|[0-9]+\s*[-~到至]\s*[0-9]+\s*[季集]",
        &s,
        true,
    )
}
pub fn non_feature_reason(input: &Value, opts: &Value) -> &'static str {
    let raw = text(input);
    let body = feature_body(&raw);
    let e = content_text(&json!(body), opts);
    let video =
        video_evidence(&body) || test(r"\bs\d{1,2}[ ._-]*e\d+\b|\b\d{1,2}x\d{2,3}\b", &e, true);
    // These are format/package markers in the remainder after title removal.
    // "Movie + Extras", a video with subtitles and a movie named Game are valid.
    if test(
        r"\b(?:ps[345]|xbox(?: one| 360)?|nintendo switch|playstation [345]) (?:video )?game\b",
        &e,
        true,
    ) {
        return "non_video";
    }
    if test(r"\b(?:subtitles?|subs) only\b|\bsub ?pack\b", &e, true) {
        // Subtitle availability is also a common language/track label on a video.
        let tracks = test(r"\.(?:mkv|mp4|avi|mov|m2ts|iso)\s*$", &body, true)
            && test(
                r"\b(?:audio|full movie|with subs|with subtitles|[ehx][ .]?26[45]|[0-9]{3,4}p|blu ?ray|web ?dl)\b",
                &e,
                true,
            );
        if !tracks {
            return "non_video";
        }
    }
    if test(
        r"\b(?:extras?|bonus(?: material| content| features?)?) only\b",
        &e,
        true,
    ) || (test(r"(?:^| )花絮(?:合集|集锦|集錦)?(?: |$)", &e, false)
        && !test(r"正片|完整电影|完整電影|(?:电影|電影) ?花絮", &e, false)
        && !test(r"[+＋含]\s*花絮", &body, false))
    {
        return "extra_content";
    }
    if test(
        r"\.(?:epub|mobi|srt|ass|ssa|nfo|txt|exe|msi|dmg|apk|deb|rpm)\s*$",
        &body,
        true,
    ) {
        return "non_video";
    }
    if !video_evidence(&body) && test(r"\.(?:mp3|flac|wav|m4a|aac|ogg|opus)\s*$", &body, true) {
        return "non_video";
    }
    if test(
        r"\b(?:pc game|dodi repack|fitgirl|(?:original (?:motion picture )?)?soundtrack|ost|original score|audio ?books?|unabridged|narrated by)\b|有声书",
        &e,
        true,
    ) {
        return "non_video";
    }
    if !video && test(r"\bmp3\b|\b\d{3} ?kbps\b", &e, true) {
        return "non_video";
    }
    if !video
        && test(
            r"\b(?:amd64|x86|wine|setup|installer|exe|dmg|apk|keygen|crack|gog)\b",
            &e,
            true,
        )
    {
        return "non_video";
    }
    if test(r"\bxxx\b", &e, true) {
        return "non_video";
    }
    if test(
        r"\b(?:trailers?|teasers?|previews?|outtakes?|scene packs?|featurettes?|sample|deleted scenes?|behind the scenes|making of|on the set|bonus features?|bonus (?:discs?|dvds?|bd)|special features?|appendices)\b|预告片|預告片|先导预告|幕后花絮|幕後花絮|制作特辑|製作特輯",
        &e,
        true,
    ) {
        return "extra_content";
    }

    let content = rx(r"^(.*?)(?:\bextras\b)", true)
        .captures(&e)
        .expect("extras");
    if let Some(c) = content {
        let prefix = c.get(1).unwrap().as_str();

        let bonus_only = identity(opts)["mediaType"] == "movie"
            && test(
                r"\b(?:\d{3,4}p|4k) extras (?:blu ?ray|b[dr]rip|dvd|web(?: ?(?:dl|rip))?|[xh] ?26[45]|hevc|av1)\b",
                &e,
                true,
            );
        if (bonus_only || !video_evidence(prefix))
            && !test(r"\bs\d{1,2}[. ]*e\d+\b|\b\d{1,2}x\d{2,3}\b", prefix, true)
        {
            return "extra_content";
        }
    }

    ""
}
pub fn listing_fields(input: &Value) -> Value {
    let raw: String = text(input).nfkc().collect();
    let r = rx(
        r"^\s*#?\s*(.*?)\s+((?:19|20)\d{2})\s*/\s*(电影|剧集|电视剧|movie|film|tv(?: series)?|series)\s*/",
        true,
    );
    if let Some(c) = r.captures(&raw).expect("card") {
        return json!({"title":format!("{} {}",c.get(1).unwrap().as_str(),c.get(2).unwrap().as_str()),"type":if test(r"^(?:电影|movie|film)$",c.get(3).unwrap().as_str(),true){"movie"}else{"tv"}});
    }
    let title = if let Some(m) = rx(
        r"\s+(?:剧情简介|简介|剧情|Overview|Plot|Synopsis)\s*[:：]",
        true,
    )
    .find(&raw)
    .expect("synopsis")
    {
        &raw[..m.start()]
    } else {
        &raw
    };
    json!({"title":title,"type":if test(r"^(?:美剧|英剧|韩剧|日剧|电视剧)[《【]",title,false){"tv"}else{""}})
}
