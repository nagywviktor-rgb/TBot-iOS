use super::super::{arg, js_string, number, string_or_empty, truthy};
use super::activity;
use serde_json::{json, Map, Value};
fn re(p: &str) -> std::sync::Arc<regex::Regex> {
    super::super::cached_regex(p)
}
pub fn normalize(v: &Value) -> String {
    normalize_btih(string_or_empty(v).trim_matches(super::super::js_whitespace)).unwrap_or_default()
}

// A v1 identity is exactly twenty bytes, written as hex or unpadded Base32.
pub fn normalize_btih(value: &str) -> Option<String> {
    if value.len() == 40 && value.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Some(value.to_ascii_lowercase());
    }
    if value.len() != 32 {
        return None;
    }
    let (mut bits, mut buffer, mut bytes) = (0, 0u32, [0u8; 20]);
    let mut dest = bytes.iter_mut();
    for c in value.bytes().map(|c| c.to_ascii_uppercase()) {
        let digit = match c {
            b'A'..=b'Z' => c - b'A',
            b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | u32::from(digit);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            *dest.next()? = (buffer >> bits) as u8;
        }
    }
    Some(hex::encode(bytes))
}

#[derive(Default)]
pub struct MagnetHashes {
    pub btih: Option<String>,
    pub btmh: Option<String>,
}

// Only an exact topic parameter identifies the download. A hybrid can have one
// identity of each type, and repeated copies have to identify the same file.
pub fn magnet_hashes(link: &str) -> Option<MagnetHashes> {
    let link = link.trim();
    if !link.get(..8)?.eq_ignore_ascii_case("magnet:?") {
        return None;
    }
    let mut ids = MagnetHashes::default();
    let query = link[8..].split('#').next()?;
    for field in query.split('&') {
        // Avoid decoding display names and long tracker URLs during every merge.
        if !field.starts_with(['x', 'X', '%']) {
            continue;
        }
        let Some((name, value)) = field.split_once('=') else {
            continue;
        };
        let name = percent_encoding::percent_decode_str(name).decode_utf8_lossy();
        if !name.eq_ignore_ascii_case("xt") {
            continue;
        }
        let value = percent_encoding::percent_decode_str(value)
            .decode_utf8()
            .ok()?;
        let Some(prefix) = value.get(..9) else {
            continue;
        };
        let raw = &value[9..];
        let (slot, hash) = if prefix.eq_ignore_ascii_case("urn:btih:") {
            (&mut ids.btih, normalize_btih(raw)?)
        } else if prefix.eq_ignore_ascii_case("urn:btmh:") {
            if raw.len() != 68
                || !raw.starts_with("1220")
                || !raw.bytes().all(|c| c.is_ascii_hexdigit())
            {
                return None;
            }
            (&mut ids.btmh, raw.to_ascii_lowercase())
        } else {
            continue;
        };
        if slot.as_ref().is_some_and(|other| other != &hash) {
            return None;
        }
        *slot = Some(hash);
    }
    (ids.btih.is_some() || ids.btmh.is_some()).then_some(ids)
}

fn link_text(value: &Value) -> std::borrow::Cow<'_, str> {
    match value.as_str() {
        Some(s) => s.trim_matches(super::super::js_whitespace).into(),
        None => string_or_empty(value)
            .trim_matches(super::super::js_whitespace)
            .to_owned()
            .into(),
    }
}

pub fn keys(row: &Value) -> Vec<String> {
    let link = link_text(if truthy(&row["magnet_link"]) {
        &row["magnet_link"]
    } else {
        &row["magnetLink"]
    });
    if link.is_empty() {
        let hash = normalize(&row["info_hash"]);
        return if hash.is_empty() {
            vec![]
        } else {
            vec![format!("btih:{hash}")]
        };
    }
    let Some(ids) = magnet_hashes(&link) else {
        return vec![];
    };
    ids.btih
        .into_iter()
        .map(|hash| format!("btih:{hash}"))
        .chain(ids.btmh.into_iter().map(|hash| format!("btmh:{hash}")))
        .collect()
}

pub fn key(row: &Value) -> String {
    keys(row)
        .into_iter()
        .next()
        .unwrap_or_else(|| fallback_key(row))
}

fn fallback_key(row: &Value) -> String {
    let link = link_text(if truthy(&row["magnet_link"]) {
        &row["magnet_link"]
    } else if truthy(&row["magnetLink"]) {
        &row["magnetLink"]
    } else {
        &row["alist_path"]
    });
    if link.is_empty() {
        return String::new();
    }
    if let Some(c) =
        re(r"^[eE][dD]2[kK]://\|[fF][iI][lL][eE]\|[^|]*\|([0-9]+)\|([a-fA-F0-9]{32})\|")
            .captures(&link)
    {
        return format!(
            "ed2k:{}:{}",
            js_string(&json!(number(&json!(&c[1])))),
            c[2].to_lowercase()
        );
    }
    share_key(&link).unwrap_or_else(|| format!("link:{link}"))
}
fn share_key(l: &str) -> Option<String> {
    let c=re(r"(?i)^https?://(?:[a-z0-9-]+\.)*(?:115|115cdn|anxia)\.com/s/([a-z0-9]{5,32})(?:[^a-z0-9]|$)").captures(l)?;
    let fid = url::Url::parse(l)
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "fid")
                .map(|(_, v)| v.into_owned())
        })
        .filter(|f| !f.is_empty());
    let code = c[1].to_ascii_lowercase();
    Some(match fid {
        Some(f) => format!("115share:{code}:{f}"),
        None => format!("115share:{code}"),
    })
}
fn all_keys(row: &Value) -> Vec<String> {
    let mut keys = keys(row);
    if keys.is_empty() {
        let fallback = fallback_key(row);
        if !fallback.is_empty() {
            keys.push(fallback);
        }
    }
    keys
}
fn same(a: &Value, b: &Value) -> bool {
    let ka = keys(a);
    let kb = keys(b);
    if !ka.is_empty() && !kb.is_empty() {
        ka.iter().any(|x| kb.contains(x))
    } else {
        let ka = key(a);
        !ka.is_empty() && ka == key(b)
    }
}

fn visit_row_titles(row: &Value, mut visit: impl FnMut(&str)) {
    if let Some(title) = row["title"].as_str() {
        let title = title.trim_matches(super::super::js_whitespace);
        if !title.is_empty() {
            visit(title);
        }
    }
    let parsed = row["title_aliases"]
        .as_str()
        .map(|s| serde_json::from_str::<Value>(s).unwrap_or(Value::Null));
    let aliases = parsed.as_ref().unwrap_or(&row["title_aliases"]);
    if let Some(aliases) = aliases.as_array() {
        for alias in aliases {
            if let Some(title) = alias.as_str() {
                let title = title.trim_matches(super::super::js_whitespace);
                if !title.is_empty() {
                    visit(title);
                }
            }
        }
    }
}
fn collect_titles<'a>(rows: impl IntoIterator<Item = &'a Value>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for row in rows {
        visit_row_titles(row, |title| {
            if seen.insert(title.to_owned()) {
                out.push(title.to_owned());
            }
        });
    }
    out
}
pub fn titles(rows: &[Value]) -> Vec<String> {
    collect_titles(rows)
}

fn score(title: &str) -> f64 {
    let stripped = re(r"(?i)https?://\S+|\bwww\.\S+").replace_all(title, "");
    let text = stripped.trim_matches(super::super::js_whitespace);
    if re(r"(?i)^(?:torrent|unknown|untitled)$").is_match(text) {
        return -100.0;
    }
    let mut s = text.encode_utf16().count().min(160) as f64 / 160.0;
    for p in [
        r"(?-u:\b)(?:19|20)[0-9]{2}(?-u:\b)",
        r"(?i)(?-u:\b)(?:720|1080|1440|2160|4320)p(?-u:\b)",
        r"(?i)(?-u:\b)(?:bluray|blu-ray|web[ .-]?dl|webrip|remux|hdtv)(?-u:\b)",
        r"(?i)(?-u:\b)(?:hevc|[xh][ .-]?26[45]|av1)(?-u:\b)",
        r"(?i)(?-u:\b)(?:hdr[0-9]*|dv|dovi|sdr)(?-u:\b)",
        r"(?i)(?-u:\b)(?:atmos|truehd|dts|aac|ddp)(?-u:\b)",
        r"(?i)(?-u:\b)S[0-9]{1,2}(?:E[0-9]{1,3})?(?-u:\b)",
    ] {
        if re(p).is_match(text) {
            s += 2.0
        }
    }
    if re(r"\p{L}").is_match(text) {
        s += 2.0
    }
    if re(r"\s/\s").is_match(text) {
        s -= 1.0
    }
    if re(r"(?i)https?://|\bwww\.").is_match(title) {
        s -= 2.0
    }
    s
}
fn better_title(title: &str, value: f64, best: &str, best_value: f64) -> bool {
    value > best_value
        || (value == best_value && title.encode_utf16().cmp(best.encode_utf16()).is_lt())
}
fn preferred_titles(titles: &[String]) -> String {
    if titles.len() == 1 {
        return titles[0].clone();
    }
    let mut best: Option<(&str, f64)> = None;
    for title in titles {
        let value = score(title);
        if best.is_none_or(|(prior, prior_value)| better_title(title, value, prior, prior_value)) {
            best = Some((title, value));
        }
    }
    best.map(|(title, _)| title.to_owned()).unwrap_or_default()
}
fn preferred(rows: &[Value]) -> String {
    preferred_titles(&titles(rows))
}

#[derive(Default)]
enum TitleAccumulator {
    #[default]
    Empty,
    Single(String),
    Many(Box<ManyTitles>),
}
impl TitleAccumulator {
    fn from_row(row: &Value) -> Self {
        let mut titles = Self::default();
        visit_row_titles(row, |title| titles.add(title));
        titles
    }
    fn add(&mut self, title: &str) {
        match self {
            Self::Empty => *self = Self::Single(title.to_owned()),
            Self::Single(existing) if existing.as_str() == title => {}
            Self::Single(_) => {
                let Self::Single(first) = std::mem::take(self) else {
                    unreachable!()
                };
                let mut many = ManyTitles::from_single(first);
                many.add(title);
                *self = Self::Many(Box::new(many));
            }
            Self::Many(many) => many.add(title),
        }
    }
    fn preferred(&self) -> &str {
        match self {
            Self::Empty => "",
            Self::Single(title) => title,
            Self::Many(many) => many.preferred(),
        }
    }
    fn promote_previous_preferred(&mut self) {
        if let Self::Many(many) = self {
            many.promote_previous_preferred();
        }
    }
    fn visit_ordered(&self, mut visit: impl FnMut(&str)) {
        match self {
            Self::Empty => {}
            Self::Single(title) => visit(title),
            Self::Many(many) => {
                for title in many.ordered() {
                    visit(title);
                }
            }
        }
    }
    fn merge_row(&mut self, next: &Value) {
        self.promote_previous_preferred();
        visit_row_titles(next, |title| self.add(title));
    }
    fn merge_group(&mut self, next: &Self) {
        self.promote_previous_preferred();

        if !next.preferred().is_empty() {
            self.add(next.preferred());
        }
        next.visit_ordered(|title| self.add(title));
    }
    fn finish(self) -> Vec<String> {
        match self {
            Self::Empty => Vec::new(),
            Self::Single(title) => vec![title],
            Self::Many(many) => (*many).finish(),
        }
    }
}
struct TitleEntry {
    title: String,
    value: Option<f64>,
    promoted: bool,
}
struct ManyTitles {
    entries: Vec<TitleEntry>,
    positions: std::collections::HashMap<String, usize>,
    promotions: Vec<usize>,
    best: usize,
}
impl ManyTitles {
    fn from_single(title: String) -> Self {
        let mut positions = std::collections::HashMap::with_capacity(2);
        positions.insert(title.clone(), 0);
        let mut entries = Vec::with_capacity(2);
        entries.push(TitleEntry {
            title,
            value: None,
            promoted: false,
        });
        Self {
            entries,
            positions,
            promotions: Vec::new(),
            best: 0,
        }
    }
    fn add(&mut self, title: &str) {
        if self.positions.contains_key(title) {
            return;
        }
        let index = self.entries.len();
        let prior_value = if let Some(value) = self.entries[self.best].value {
            value
        } else {
            let value = score(&self.entries[self.best].title);
            self.entries[self.best].value = Some(value);
            value
        };
        let value = score(title);
        if better_title(title, value, &self.entries[self.best].title, prior_value) {
            self.best = index;
        }
        self.positions.insert(title.to_owned(), index);
        self.entries.push(TitleEntry {
            title: title.to_owned(),
            value: Some(value),
            promoted: false,
        });
    }
    fn preferred(&self) -> &str {
        &self.entries[self.best].title
    }
    fn promote_previous_preferred(&mut self) {
        if !self.entries[self.best].promoted {
            self.entries[self.best].promoted = true;
            self.promotions.push(self.best);
        } else {
            debug_assert_eq!(self.promotions.last(), Some(&self.best));
        }
    }
    fn ordered(&self) -> impl Iterator<Item = &str> {
        self.promotions
            .iter()
            .rev()
            .map(|&i| self.entries[i].title.as_str())
            .chain(
                self.entries
                    .iter()
                    .filter(|entry| !entry.promoted)
                    .map(|entry| entry.title.as_str()),
            )
    }
    fn finish(self) -> Vec<String> {
        let mut entries = self.entries;
        let mut out = Vec::with_capacity(entries.len());
        for index in self.promotions.into_iter().rev() {
            out.push(std::mem::take(&mut entries[index].title));
        }
        out.extend(
            entries
                .into_iter()
                .filter(|entry| !entry.promoted)
                .map(|entry| entry.title),
        );
        out
    }
}

fn sources(rows: &[Value]) -> String {
    let mut out = vec![];
    for r in rows {
        for s in string_or_empty(r).split(',') {
            let s = s.trim_matches(super::super::js_whitespace).to_string();
            if !s.is_empty() && !out.contains(&s) {
                out.push(s)
            }
        }
    }
    out.join(",")
}
fn set_optional(m: &mut Map<String, Value>, key: &str, v: Option<&Value>) {
    if let Some(v) = v {
        m.insert(key.into(), v.clone());
    } else {
        m.shift_remove(key);
    }
}
fn pair(first: &Value, next: &Value) -> Value {
    let aliases = collect_titles([first, next]);
    let title = preferred_titles(&aliases);
    pair_with_titles(first, next, title, json!(aliases))
}
fn pair_with_titles(first: &Value, next: &Value, title: String, aliases: Value) -> Value {
    let mut out = first.as_object().cloned().unwrap_or_default();
    let use_next = !truthy(&first["magnet_link"]) && truthy(&next["magnet_link"]);
    let mut magnet = if use_next {
        next.get("magnet_link")
    } else {
        first.get("magnet_link")
    }
    .cloned();
    let fkeys = keys(&json!({"magnet_link":magnet}));
    if magnet
        .as_ref()
        .map(string_or_empty)
        .unwrap_or_default()
        .to_ascii_lowercase()
        .starts_with("magnet:")
    {
        let mut s = string_or_empty(magnet.as_ref().unwrap());
        for k in keys(first).into_iter().chain(keys(next)) {
            if !fkeys.contains(&k) {
                let at = s.find('#').unwrap_or(s.len());
                s.insert_str(at, &format!("&xt=urn:{k}"))
            }
        }
        magnet = Some(json!(s))
    }
    out.insert("title".into(), json!(title));
    set_optional(
        &mut out,
        "id",
        if use_next {
            next.get("id")
                .filter(|v| !v.is_null())
                .or_else(|| first.get("id"))
        } else {
            first.get("id")
        },
    );
    set_optional(&mut out, "magnet_link", magnet.as_ref());
    let meta = activity::merge(&first["resource_meta"], &next["resource_meta"]);
    set_optional(
        &mut out,
        "resource_meta",
        if meta.is_null() { None } else { Some(&meta) },
    );
    out.insert("title_aliases".into(), aliases);
    out.insert(
        "source".into(),
        json!(sources(&[first["source"].clone(), next["source"].clone()])),
    );
    for k in ["seeders", "leechers"] {
        let n = |v: &Value| {
            let n = number(v);
            if n.is_nan() || n == 0.0 {
                0.0
            } else {
                n
            }
        };
        out.insert(k.into(), json!(n(&first[k]).max(n(&next[k]))));
    }
    for k in ["size_bytes", "size_text", "info_hash"] {
        set_optional(
            &mut out,
            k,
            first.get(k).filter(|v| truthy(v)).or_else(|| next.get(k)),
        );
    }
    set_optional(
        &mut out,
        "bm25_rank",
        first
            .get("bm25_rank")
            .filter(|v| !v.is_null())
            .or_else(|| next.get("bm25_rank")),
    );
    out.insert("_altMagnets".into(), json!([]));
    Value::Object(out)
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub input_id: String,
    pub alternative_index: Option<usize>,
}
impl Origin {
    pub fn to_json(&self) -> Value {
        json!({"inputId":self.input_id,"alternativeIndex":self.alternative_index})
    }
}
#[derive(Clone, Debug)]
pub struct Projection {
    pub projection_id: String,
    pub item: Value,
    pub input_ids: Vec<String>,
    pub representative_origin: Origin,
    pub origins: Vec<Origin>,
    pub identity_keys: Vec<String>,
}
impl Projection {
    pub fn into_json(self) -> Value {
        let mut value = json!({
            "projectionId": self.projection_id, "item": null, "inputIds": self.input_ids,
            "representativeOrigin": self.representative_origin.to_json(),
            "origins": self.origins.iter().map(Origin::to_json).collect::<Vec<_>>(),
            "identityKeys": self.identity_keys
        });
        value["item"] = self.item;
        value
    }
}
#[derive(Clone)]
struct TracedRow {
    item: Value,
    origins: Vec<Origin>,
}
fn spread(row: Value) -> Result<Value, String> {
    let mut out = Map::new();
    match row {
        Value::Object(m) => return Ok(Value::Object(m)),
        Value::Array(a) => {
            for (i, v) in a.into_iter().enumerate() {
                out.insert(i.to_string(), v);
            }
        }
        Value::String(s) => {
            for (i, c) in s.encode_utf16().enumerate() {
                let Some(c) = char::from_u32(c as u32) else {
                    return Err("JavaScript spread contains an isolated UTF-16 surrogate outside the JSON boundary.".into());
                };
                out.insert(i.to_string(), json!(c.to_string()));
            }
        }
        _ => {}
    }
    Ok(Value::Object(out))
}
fn expand_traced(row: Value, origin: Option<Origin>) -> Vec<TracedRow> {
    let origins = origin.clone().into_iter().collect::<Vec<_>>();
    let Some(alts) = row["_altMagnets"].as_array().filter(|a| !a.is_empty()) else {
        return vec![TracedRow { item: row, origins }];
    };
    let mut primary = TracedRow {
        item: row.clone(),
        origins,
    };
    primary.item["_altMagnets"] = json!([]);
    let mut separate = vec![];
    for (index, alt) in alts.iter().enumerate() {
        if !truthy(&alt["magnet_link"]) {
            continue;
        }
        let mut c = row.as_object().cloned().unwrap_or_default();
        if let Some(a) = alt.as_object() {
            c.extend(a.clone())
        }
        set_optional(
            &mut c,
            "id",
            alt.get("id")
                .filter(|v| !v.is_null())
                .or_else(|| row.get("id")),
        );
        for k in ["title", "source"] {
            set_optional(
                &mut c,
                k,
                alt.get(k).filter(|v| truthy(v)).or_else(|| row.get(k)),
            );
        }
        c.insert(
            "title_aliases".into(),
            json!(titles(std::slice::from_ref(if truthy(&alt["title"]) {
                alt
            } else {
                &row
            }))),
        );
        for k in ["info_hash", "alist_path"] {
            c.insert(
                k.into(),
                if truthy(&alt[k]) {
                    alt[k].clone()
                } else {
                    json!("")
                },
            );
        }
        c.insert("_altMagnets".into(), json!([]));
        c.insert(
            "_resolveAlt".into(),
            json!(alt["id"].is_null() || alt["id"] == row["id"]),
        );
        let mut candidate = Value::Object(c);
        let origins = origin
            .as_ref()
            .map(|o| Origin {
                input_id: o.input_id.clone(),
                alternative_index: Some(index),
            })
            .into_iter()
            .collect::<Vec<_>>();
        if same(&primary.item, &candidate) {
            primary.item = pair(&primary.item, &candidate);
            primary.origins.extend(origins)
        } else {
            if !truthy(&alt["resource_meta"]) && truthy(&candidate["resource_meta"]) {
                let mut m = activity::metadata(&candidate["resource_meta"]);
                m.shift_remove("activity");
                if m.is_empty() {
                    candidate
                        .as_object_mut()
                        .unwrap()
                        .shift_remove("resource_meta");
                } else {
                    candidate["resource_meta"] =
                        json!(super::super::js_json_stringify(&Value::Object(m)))
                }
            }
            separate.push(TracedRow {
                item: candidate,
                origins,
            })
        }
    }
    let mut out = vec![primary];
    out.extend(separate);
    out
}
struct MergeGroup {
    row: TracedRow,
    keys: Vec<String>,
    titles: TitleAccumulator,
    materialize_titles: bool,
}
impl MergeGroup {
    fn merge_row(&mut self, next: TracedRow) {
        self.titles.merge_row(&next.item);
        self.row.item = pair_with_titles(
            &self.row.item,
            &next.item,
            self.titles.preferred().to_owned(),
            Value::Null,
        );
        self.row.origins.extend(next.origins);
        self.materialize_titles = true;
    }
    fn merge_group(&mut self, next: Self) {
        self.titles.merge_group(&next.titles);
        self.row.item = pair_with_titles(
            &self.row.item,
            &next.row.item,
            self.titles.preferred().to_owned(),
            Value::Null,
        );
        self.row.origins.extend(next.row.origins);
        self.keys.extend(next.keys);
        self.materialize_titles = true;
    }
    fn finish(mut self) -> (TracedRow, Vec<String>) {
        if self.materialize_titles {
            self.row.item["title_aliases"] = json!(self.titles.finish());
        }
        (self.row, self.keys)
    }
}

/// Keep original title votes and transitive keys until the last chunk. Merging
/// already materialized winners again can change ties and drop aliases.
#[derive(Default)]
pub struct ReleaseMerger {
    groups: Vec<Option<MergeGroup>>,
    key_groups: std::collections::HashMap<String, usize>,
    coalesced: usize,
}

impl ReleaseMerger {
    pub fn len(&self) -> usize {
        self.groups.len() - self.coalesced
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn append(&mut self, rows: Vec<Value>) -> Result<(), String> {
        self.ingest(rows.into_iter(), None, false)
    }

    pub fn finish(self) -> Vec<Value> {
        self.groups
            .into_iter()
            .flatten()
            .map(|g| {
                let mut item = g.finish().0.item;
                // Match the public dispatch boundary, including integer JSON types.
                crate::canonicalize_json_numbers(&mut item);
                item
            })
            .collect()
    }

    fn ingest(
        &mut self,
        rows: impl Iterator<Item = Value>,
        input_ids: Option<&[String]>,
        mutate: bool,
    ) -> Result<(), String> {
        let groups = &mut self.groups;
        let key_groups = &mut self.key_groups;
        for (index, row) in rows.enumerate() {
            if !truthy(&row) {
                continue;
            }
            let origin = input_ids.map(|ids| Origin {
                input_id: ids[index].clone(),
                alternative_index: None,
            });
            for mut candidate in expand_traced(row, origin) {
                let ks = all_keys(&candidate.item);
                let mut matches = Vec::new();
                let mut matched_groups = std::collections::HashSet::new();

                for key in &ks {
                    if let Some(&i) = key_groups.get(key) {
                        if matched_groups.insert(i) {
                            matches.push(i)
                        }
                    }
                }
                if let Some(&i) = matches.iter().min() {
                    let mut merged = groups[i].take().unwrap();
                    merged.merge_row(candidate);
                    for &j in &matches {
                        if j == i {
                            continue;
                        }
                        merged.merge_group(groups[j].take().unwrap());
                        self.coalesced += 1;
                    }
                    merged.keys.extend(ks);
                    merged.keys.sort();
                    merged.keys.dedup();
                    for key in &merged.keys {
                        key_groups.insert(key.clone(), i);
                    }
                    groups[i] = Some(merged);
                } else {
                    let titles = TitleAccumulator::from_row(&candidate.item);
                    if mutate {
                        if candidate.item.is_array() {
                            groups.push(Some(MergeGroup {
                                row: candidate,
                                keys: ks,
                                titles,
                                materialize_titles: false,
                            }));
                            continue;
                        }
                        if !candidate.item.is_object() {
                            return Err(
                                "Cannot assign release fields to a primitive in mutate mode."
                                    .into(),
                            );
                        }
                    } else {
                        candidate.item = spread(candidate.item)?;
                    }

                    candidate.item["title_aliases"] = Value::Null;
                    candidate.item["title"] = json!(titles.preferred());
                    let i = groups.len();
                    for key in &ks {
                        key_groups.insert(key.clone(), i);
                    }
                    groups.push(Some(MergeGroup {
                        row: candidate,
                        keys: ks,
                        titles,
                        materialize_titles: true,
                    }));
                }
            }
        }
        Ok(())
    }
}

fn merge_core(
    rows: impl Iterator<Item = Value>,
    input_ids: Option<&[String]>,
    mutate: bool,
) -> Result<Vec<(TracedRow, Vec<String>)>, String> {
    let mut merger = ReleaseMerger::default();
    merger.ingest(rows, input_ids, mutate)?;
    Ok(merger
        .groups
        .into_iter()
        .flatten()
        .map(MergeGroup::finish)
        .collect())
}

pub fn expanded_releases(row: Value) -> impl Iterator<Item = Value> {
    expand_traced(row, None).into_iter().map(|r| r.item)
}
fn expand(row: &Value) -> Vec<Value> {
    expanded_releases(row.clone()).collect()
}
pub(crate) fn merge(rows: &[Value], mutate: bool) -> Result<Value, String> {
    Ok(Value::Array(
        merge_core(rows.iter().cloned(), None, mutate)?
            .into_iter()
            .map(|g| g.0.item)
            .collect(),
    ))
}
pub fn merge_traced(rows: &[Value], input_ids: &[String]) -> Result<Vec<Projection>, String> {
    if rows.len() != input_ids.len() {
        return Err("inputIds must match items.".into());
    }
    if rows.iter().any(|r| !r.is_object()) {
        return Err("Projection items must be objects.".into());
    }
    merge_traced_rows(rows.iter().cloned(), input_ids)
}
pub(crate) fn merge_traced_rows(
    rows: impl ExactSizeIterator<Item = Value>,
    input_ids: &[String],
) -> Result<Vec<Projection>, String> {
    if rows.len() != input_ids.len() {
        return Err("inputIds must match items.".into());
    }
    merge_core(rows, Some(input_ids), false)?
        .into_iter()
        .enumerate()
        .map(|(i, (row, keys))| {
            let representative_origin = row
                .origins
                .first()
                .cloned()
                .ok_or("Missing projection origin")?;
            let mut ids = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for o in &row.origins {
                if seen.insert(o.input_id.as_str()) {
                    ids.push(o.input_id.clone())
                }
            }
            Ok(Projection {
                projection_id: format!("projection-{i}"),
                item: row.item,
                input_ids: ids,
                representative_origin,
                origins: row.origins,
                identity_keys: keys,
            })
        })
        .collect()
}

pub fn dispatch(path: &str, a: &[Value]) -> Option<Result<Value, String>> {
    let k = path.strip_prefix("release-identity.")?;
    Some(Ok(match k {
        "normalizeBtih" => json!(normalize(arg(a, 0))),
        "torrentKeys" => json!(keys(arg(a, 0))),
        "keyOf" => json!(key(arg(a, 0))),
        "keysOf" => json!(all_keys(arg(a, 0))),
        "sameRelease" => json!(same(arg(a, 0), arg(a, 1))),
        "titlesOf" => json!(titles(a)),
        "preferredTitle" => json!(preferred(a)),
        "mergeSources" => json!(sources(a)),
        "mergePair" => pair(arg(a, 0), arg(a, 1)),
        "expandAlternatives" => json!(expand(arg(a, 0))),
        "mergeRows" => {
            return Some(merge(
                arg(a, 0).as_array().map(Vec::as_slice).unwrap_or(&[]),
                truthy(arg(a, 1)),
            ))
        }
        _ => return None,
    }))
}
