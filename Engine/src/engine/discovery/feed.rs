use super::{
    f, interleave, items_of, key_of, obj, ord, params, s, shuffle, titles, unique, Failure,
    Service, Title, DAY, MINUTES_15,
};
use crate::engine::jsv::{self, num, string, string_or, truthy};
use chrono::{Datelike, NaiveDate};
use futures::future::FutureExt;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

static YEAR: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[0-9]{4}$").unwrap());

fn saved_wall_key(media: &str, page: i64) -> String {
    format!("saved-opening-v1:{media}:{page}")
}

struct Source {
    endpoint: String,
    kind: String,
    params: Map<String, Value>,
}

fn feed_sources(media: &str) -> Vec<Source> {
    let mut sources = vec![Source {
        endpoint: format!("/trending/{media}/week"),
        kind: media.into(),
        params: Map::new(),
    }];
    for kind in ["movie", "tv"] {
        if media != "all" && media != kind {
            continue;
        }
        sources.push(Source {
            endpoint: format!("/{kind}/popular"),
            kind: kind.into(),
            params: Map::new(),
        });
        sources.push(Source {
            endpoint: format!("/{kind}/top_rated"),
            kind: kind.into(),
            params: Map::new(),
        });
    }
    for (movie_genre, tv_genre, votes) in [
        (878, Some(10765), 120),
        (27, None, 120),
        (18, Some(18), 200),
        (35, Some(35), 200),
    ] {
        let kind = if media == "tv" { "tv" } else { "movie" };
        let genre = if kind == "tv" {
            tv_genre
        } else {
            Some(movie_genre)
        };
        if let Some(genre) = genre {
            sources.push(Source {
                endpoint: format!("/discover/{kind}"),
                kind: kind.into(),
                params: params(&[
                    ("with_genres", json!(genre)),
                    ("sort_by", json!("popularity.desc")),
                    ("vote_count.gte", json!(votes)),
                    ("include_adult", json!(false)),
                ]),
            });
        }
    }
    sources
}

struct Stream {
    kind: String,
    next: Option<i64>,
    items: VecDeque<Title>,
}

impl Clone for Stream {
    fn clone(&self) -> Self {
        Stream {
            kind: self.kind.clone(),
            next: self.next,
            items: self.items.clone(),
        }
    }
}

struct SessionData {
    pages: Vec<Value>,
    streams: Vec<Stream>,
    seen: HashSet<String>,
}

pub(super) struct Session {
    at: i64,
    data: tokio::sync::Mutex<SessionData>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filters {
    pub year: String,
    pub country: String,
    pub genre: String,
    pub language: String,
    pub sort: String,
}

impl Service {
    pub async fn filter_options(self: &Arc<Self>) -> Result<Value, Failure> {
        let (movies, tv) = futures::future::try_join(
            self.get("/genre/movie/list", Map::new(), DAY),
            self.get("/genre/tv/list", Map::new(), DAY),
        )
        .await?;

        let categories: [(&str, &[i64], &[i64]); 8] = [
            ("Drama", &[18], &[18]),
            ("Comedy", &[35], &[35]),
            ("Thriller", &[53], &[]),
            ("Documentary", &[99], &[99]),
            ("Romance", &[10749], &[]),
            ("Sci-fi", &[878], &[10765]),
            ("Horror", &[27], &[]),
            ("Animation", &[16], &[16]),
        ];
        let ids = |data: &Value| -> HashSet<String> {
            data.get("genres")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|g| string(g.get("id")))
                .collect()
        };
        let (movie_ids, tv_ids) = (ids(&movies), ids(&tv));
        let genres: Vec<Value> = categories
            .iter()
            .map(|(name, movie, tv)| {
                let movie: Vec<i64> = movie
                    .iter()
                    .copied()
                    .filter(|id| movie_ids.contains(&id.to_string()))
                    .collect();
                let tv: Vec<i64> = tv
                    .iter()
                    .copied()
                    .filter(|id| tv_ids.contains(&id.to_string()))
                    .collect();
                json!({ "name": name, "movie": movie, "tv": tv })
            })
            .filter(|g| {
                g["movie"]
                    .as_array()
                    .map(|a| !a.is_empty())
                    .unwrap_or(false)
                    || g["tv"].as_array().map(|a| !a.is_empty()).unwrap_or(false)
            })
            .collect();
        Ok(json!({
            "countries": [{ "code": "US", "name": "USA" }, { "code": "GB", "name": "UK" }, { "code": "others", "name": "Others" }],
            "genres": genres,
        }))
    }

    pub fn feed_filters(&self, raw: &Map<String, Value>) -> Result<Filters, Failure> {
        let text = |key: &str| string_or(&[raw.get(key)]);
        let sort = if truthy(raw.get("sort")) {
            string(raw.get("sort"))
        } else {
            "recommended".into()
        };
        let filters = Filters {
            year: text("year"),
            country: text("country"),
            genre: text("genre"),
            language: text("language"),
            sort,
        };
        let this_year: f64 = self.today()[..4].parse().unwrap_or(0.0);
        let year = &filters.year;
        let bad_year = !year.is_empty()
            && !["recent", "2020s", "2010s", "2000s", "older"].contains(&year.as_str())
            && (!YEAR.is_match(year)
                || jsv::number_from_str(year) < 1870.0
                || jsv::number_from_str(year) > this_year);
        if bad_year
            || !["", "US", "GB", "others"].contains(&filters.country.as_str())
            || !["", "en", "others"].contains(&filters.language.as_str())
            || jsv::len16(&filters.genre) > 80
            || !["recommended", "popularity", "release-date"].contains(&filters.sort.as_str())
        {
            return Err(Failure::new(400, "Invalid Discovery filters."));
        }
        Ok(filters)
    }

    async fn filtered_feed(
        self: &Arc<Self>,
        media: &str,
        page: i64,
        filters: &Filters,
    ) -> Result<Value, Failure> {
        let mut genre: Option<Value> = None;
        if !filters.genre.is_empty() {
            let options = self.filter_options().await?;
            genre = options["genres"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|g| g["name"] == json!(filters.genre))
                .cloned();
            if genre.is_none() {
                return Err(Failure::new(400, "Unknown genre."));
            }
        }
        let mut origin = filters.country.clone();
        if origin == "others" {
            let countries = self
                .get("/configuration/countries", Map::new(), DAY)
                .await?;
            origin = countries
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| string(c.get("iso_3166_1")))
                .filter(|code| {
                    code.len() == 2
                        && code.bytes().all(|b| b.is_ascii_uppercase())
                        && code != "US"
                        && code != "GB"
                })
                .collect::<Vec<_>>()
                .join("|");
            if origin.is_empty() {
                return Err(Failure::new(
                    503,
                    "Other countries could not be loaded. Please retry.",
                ));
            }
        }
        let mut languages = filters.language.clone();
        if languages == "others" {
            let list = self
                .get("/configuration/languages", Map::new(), DAY)
                .await?;
            languages = list
                .as_array()
                .into_iter()
                .flatten()
                .map(|l| string(l.get("iso_639_1")))
                .filter(|code| {
                    code.len() == 2 && code.bytes().all(|b| b.is_ascii_lowercase()) && code != "en"
                })
                .collect::<Vec<_>>()
                .join("|");
            if languages.is_empty() {
                return Err(Failure::new(
                    503,
                    "Other languages could not be loaded. Please retry.",
                ));
            }
        }
        let key = serde_json::to_string(&json!([media, {
            "year": filters.year, "country": filters.country, "genre": filters.genre, "language": filters.language, "sort": filters.sort
        }, self.today()]))
        .unwrap_or_default();
        let genre_ids = |kind: &str| -> Vec<String> {
            genre
                .as_ref()
                .and_then(|g| g[kind].as_array())
                .map(|ids| ids.iter().map(|id| string(Some(id))).collect())
                .unwrap_or_default()
        };
        let session = {
            let mut sessions = self.filtered.lock();
            let existing = sessions.get(&key).cloned();
            match existing {
                Some(session) if !(page == 1 && self.now_ms() - session.at > MINUTES_15) => {
                    sessions.shift_remove(&key);
                    sessions.insert(key.clone(), session.clone());
                    session
                }
                _ => {
                    let streams = ["movie", "tv"]
                        .iter()
                        .filter(|kind| {
                            (media == "all" || media == **kind)
                                && (genre.is_none() || !genre_ids(kind).is_empty())
                        })
                        .map(|kind| Stream {
                            kind: kind.to_string(),
                            next: Some(1),
                            items: VecDeque::new(),
                        })
                        .collect();
                    let session = Arc::new(Session {
                        at: self.now_ms(),
                        data: tokio::sync::Mutex::new(SessionData {
                            pages: Vec::new(),
                            streams,
                            seen: HashSet::new(),
                        }),
                    });
                    sessions.shift_remove(&key);
                    sessions.insert(key.clone(), session.clone());
                    while sessions.len() > 12 {
                        sessions.shift_remove_index(0);
                    }
                    session
                }
            }
        };
        let by_date = filters.sort == "release-date";
        let compare = move |a: &Title, b: &Title| {
            let first = if by_date {
                s(b, "releaseDate").cmp(s(a, "releaseDate"))
            } else {
                ord(f(b, "popularity") - f(a, "popularity"))
            };
            first.then_with(|| key_of(a).cmp(&key_of(b)))
        };

        let mut data = session.data.lock().await;
        if page as usize > data.pages.len() + 1 {
            return Err(Failure::new(400, "Load Discovery pages in order."));
        }
        if let Some(existing) = data.pages.get(page as usize - 1) {
            return Ok(existing.clone());
        }

        let mut streams = data.streams.clone();
        let mut seen = data.seen.clone();
        let mut items: Vec<Title> = Vec::new();
        let mut is_stale = false;
        let today = self.today();
        let range = year_range(&filters.year, &today);
        while items.len() < 20 {
            let fills = streams.iter_mut().map(|stream| {
                let this = self.clone();
                let seen = &seen;
                let (origin, languages, filters, range, today) =
                    (&origin, &languages, filters, &range, &today);
                let ids = genre_ids(&stream.kind);
                let has_genre = genre.is_some();
                async move {
                    let mut stale_any = false;
                    let mut skipped = 0;
                    while stream.items.is_empty() && stream.next.is_some() && {
                        skipped += 1;
                        skipped <= 5
                    } {
                        let kind = stream.kind.clone();
                        let date_key = if kind == "tv" {
                            "first_air_date"
                        } else {
                            "primary_release_date"
                        };
                        let sort_by = if filters.sort == "release-date" {
                            format!("{date_key}.desc")
                        } else {
                            "popularity.desc".into()
                        };
                        let mut query = params(&[
                            ("include_adult", json!(false)),
                            ("sort_by", json!(sort_by)),
                            (&format!("{date_key}.lte"), json!(today)),
                        ]);
                        if kind == "tv" {
                            query.insert("include_null_first_air_dates".into(), json!(false));
                        }
                        if let Some((start, end)) = range {
                            if !start.is_empty() {
                                query.insert(format!("{date_key}.gte"), json!(start));
                            }
                            query.insert(format!("{date_key}.lte"), json!(end));
                        } else if !filters.year.is_empty() {
                            let key = if kind == "tv" {
                                "first_air_date_year"
                            } else {
                                "primary_release_year"
                            };
                            query.insert(key.into(), num(jsv::number_from_str(&filters.year)));
                        }
                        if !origin.is_empty() {
                            query.insert("with_origin_country".into(), json!(origin));
                        }
                        if !languages.is_empty() {
                            query.insert("with_original_language".into(), json!(languages));
                        }
                        if has_genre {
                            query.insert("with_genres".into(), json!(ids.join("|")));
                        }
                        let next = stream.next.unwrap_or(1);
                        let data = this
                            .list(&format!("/discover/{kind}"), &kind, next, &query)
                            .await?;
                        stale_any |= truthy(data.get("stale"));
                        let mut fresh: Vec<Title> = items_of(&data)
                            .into_iter()
                            .filter(|t| !seen.contains(&key_of(t)))
                            .collect();
                        fresh.sort_by(compare);
                        stream.items = fresh.into();
                        stream.next = if truthy(data.get("hasMore")) {
                            Some(next + 1)
                        } else {
                            None
                        };
                    }
                    Ok::<_, Failure>(stale_any)
                }
            });
            let results = futures::future::try_join_all(fills).await?;
            is_stale |= results.into_iter().any(|x| x);

            if streams
                .iter()
                .any(|s| s.items.is_empty() && s.next.is_some())
            {
                break;
            }
            let mut best: Option<usize> = None;
            for (index, stream) in streams.iter().enumerate() {
                let Some(head) = stream.items.front() else {
                    continue;
                };
                match best {
                    Some(current)
                        if compare(streams[current].items.front().unwrap(), head)
                            != std::cmp::Ordering::Greater => {}
                    _ => best = Some(index),
                }
            }
            let Some(best) = best else { break };
            let item = streams[best].items.pop_front().expect("head");
            let key = key_of(&item);
            if seen.contains(&key) {
                continue;
            }
            seen.insert(key);
            items.push(item);
        }
        items.sort_by(compare);
        let more = page < 450
            && streams
                .iter()
                .any(|s| !s.items.is_empty() || s.next.is_some());
        let result = json!({ "items": titles(&items), "page": page, "nextPage": if more { json!(page + 1) } else { Value::Null }, "stale": is_stale });
        data.streams = streams;
        data.seen = seen;
        data.pages.push(result.clone());
        Ok(result)
    }

    fn without_likes(&self, items: Vec<Title>, media: &str) -> Result<Vec<Title>, Failure> {
        // The iPhone keeps current Likes separately. A damaged legacy file
        // must not turn a valid discovery response into a server error.
        let liked = self.store.keys().unwrap_or_default();
        Ok(items
            .into_iter()
            .filter(|t| {
                !liked.contains(&key_of(t)) && (media == "all" || s(t, "mediaType") == media)
            })
            .collect())
    }

    pub async fn opening_page(self: &Arc<Self>, media: &str, page: f64) -> Result<Value, Failure> {
        let page = Self::check_feed(media, page)?;
        if page > 2 {
            return Err(Failure::new(400, "Invalid Discovery opening page."));
        }
        let source = feed_sources(media).remove(0);
        let data = self
            .list(&source.endpoint, &source.kind, page, &source.params)
            .await?;

        if let Some(disk) = self
            .disk
            .clone()
            .filter(|_| !truthy(data.get("stale")) && !items_of(&data).is_empty())
        {
            let (key, value, at) = (saved_wall_key(media, page), data.clone(), self.now_ms());
            tokio::spawn(async move { disk.save_metadata(key, &value, at).await });
        }
        let items = self.without_likes(unique(items_of(&data)), media)?;
        let mut data = obj(data);
        data.insert("items".into(), titles(&items));
        Ok(Value::Object(data))
    }

    pub async fn saved_opening_page(
        self: &Arc<Self>,
        media: &str,
        page: f64,
    ) -> Result<Value, Failure> {
        let page = Self::check_feed(media, page)?;
        if page > 2 {
            return Err(Failure::new(400, "Invalid Discovery opening page."));
        }
        let saved = match &self.disk {
            Some(disk) => disk.metadata(saved_wall_key(media, page)).await,
            None => None,
        };
        let Some(saved) = saved else {
            return Ok(json!({ "items": [], "saved": true, "savedAt": Value::Null }));
        };
        let items = self.without_likes(unique(items_of(&saved.value)), media)?;
        Ok(json!({ "items": titles(&items), "saved": true, "savedAt": saved.at }))
    }

    pub async fn opening(self: &Arc<Self>, media: &str) -> Result<Value, Failure> {
        Self::check_feed(media, 1.0)?;
        let source = feed_sources(media).remove(0);
        let (first, second) = futures::future::join(
            self.list(&source.endpoint, &source.kind, 1, &source.params),
            self.list(&source.endpoint, &source.kind, 2, &source.params),
        )
        .await;
        let first = first?;
        let next = match second {
            Ok(value) if truthy(first.get("hasMore")) => Some(value),
            _ => None,
        };
        let is_stale = truthy(first.get("stale"))
            || next
                .as_ref()
                .map(|n| truthy(n.get("stale")))
                .unwrap_or(false);
        let mut all = items_of(&first);
        if let Some(next) = &next {
            all.extend(items_of(next));
        }
        let items = self.without_likes(unique(all), media)?;
        let mut data = obj(first);
        data.insert("stale".into(), json!(is_stale));
        data.insert("items".into(), titles(&items));
        Ok(Value::Object(data))
    }

    pub async fn feed(
        self: &Arc<Self>,
        media: &str,
        page: f64,
        raw_filters: &Map<String, Value>,
    ) -> Result<Value, Failure> {
        let page = Self::check_feed(media, page)?;
        let filters = self.feed_filters(raw_filters)?;
        if !filters.year.is_empty()
            || !filters.country.is_empty()
            || !filters.genre.is_empty()
            || !filters.language.is_empty()
            || filters.sort != "recommended"
        {
            return self.filtered_feed(media, page, &filters).await;
        }
        let this = self.clone();
        let m = media.to_string();
        let work = async move {
            let sources = feed_sources(&m);
            let results = futures::future::join_all(sources.iter().map(|source| this.list(&source.endpoint, &source.kind, page, &source.params))).await;
            let total = results.len();
            let mut first_error = None;
            let mut lists = Vec::new();
            for result in results {
                match result {
                    Ok(list) => lists.push(list),
                    Err(error) => {
                        first_error.get_or_insert(error);
                    }
                }
            }
            if lists.is_empty() {
                return Err(first_error.unwrap_or_else(|| Failure::new(503, "TMDB could not be reached. Check your connection or proxy and retry.")));
            }
            let item_lists: Vec<Vec<Title>> = lists.iter().map(items_of).collect();
            let incomplete = lists.len() != total;
            let more = page < 450 && (incomplete || lists.iter().any(|l| truthy(l.get("hasMore"))));
            Ok(json!({
                "items": titles(&shuffle(unique(interleave(&item_lists)))),
                "page": page,
                "nextPage": if more { json!(page + 1) } else { Value::Null },
                "stale": lists.iter().any(|l| truthy(l.get("stale"))),
                "warning": if incomplete { json!("Some titles could not be loaded. You can retry or keep browsing.") } else { Value::Null },
            }))
        }
        .boxed();
        let key = format!("feed:{media}:{page}:{}", self.today());

        if page > 1 && raw_filters.get("refresh").and_then(Value::as_str) == Some("1") {
            self.cache.lock().remove(&key);
        }
        let data = self.cached(key, MINUTES_15, work).await?;

        let items = self.without_likes(items_of(&data), media)?;
        let mut data = obj(data);
        data.insert("items".into(), titles(&items));
        Ok(Value::Object(data))
    }
}

fn year_range(year: &str, end: &str) -> Option<(String, String)> {
    match year {
        "recent" => {
            let date = NaiveDate::parse_from_str(end, "%Y-%m-%d").ok()?;
            let (y, m) = (date.year() - 1, date.month());
            let last = NaiveDate::from_ymd_opt(
                if m == 12 { y + 1 } else { y },
                if m == 12 { 1 } else { m + 1 },
                1,
            )?
            .pred_opt()?
            .day();
            let start = NaiveDate::from_ymd_opt(y, m, date.day().min(last))?;
            Some((start.format("%Y-%m-%d").to_string(), end.to_string()))
        }
        "older" => Some((
            String::new(),
            if end < "1999-12-31" {
                end.to_string()
            } else {
                "1999-12-31".into()
            },
        )),
        "2020s" | "2010s" | "2000s" => {
            let first: i32 = year[..4].parse().ok()?;
            let last = format!("{}-12-31", first + 9);
            Some((
                format!("{first}-01-01"),
                if end < last.as_str() {
                    end.to_string()
                } else {
                    last
                },
            ))
        }
        _ => None,
    }
}
