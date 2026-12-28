use super::{
    f, has_more_pages, interleave, items_of, key_of, normalize, obj, ord, paginate, params,
    rank_recommendations, s, shuffle, titles, unique, valid_date, Failure, Service, Title, DAY,
    MEDIA, MINUTES_15, ROWS,
};
use crate::engine::jsv::{string, truthy};
use futures::future::{BoxFuture, FutureExt};
use indexmap::IndexMap;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::sync::Arc;

impl Service {
    async fn mixed(
        self: &Arc<Self>,
        movie: &str,
        tv: &str,
        media: &str,
        page: i64,
        extra: &Map<String, Value>,
    ) -> Result<Value, Failure> {
        if media != "all" {
            return self
                .list(
                    if media == "movie" { movie } else { tv },
                    media,
                    page,
                    extra,
                )
                .await;
        }
        let upstream = (page + 1) / 2;
        let (a, b) = futures::future::try_join(
            self.list(movie, "movie", upstream, extra),
            self.list(tv, "tv", upstream, extra),
        )
        .await?;
        let joined = interleave(&[items_of(&a), items_of(&b)]);

        let (items, more) = paginate(&joined, 2 - page % 2);
        Ok(json!({
            "items": titles(&items),
            "hasMore": more || truthy(a.get("hasMore")) || truthy(b.get("hasMore")),
            "stale": truthy(a.get("stale")) || truthy(b.get("stale")),
        }))
    }

    async fn releases(self: &Arc<Self>, kind: &str, page: i64) -> Result<Value, Failure> {
        let end = self.today();
        let begin = self.days_ago(90);
        let types: Vec<i64> = if kind == "digital" {
            vec![4]
        } else {
            vec![2, 3]
        };
        let joined = types
            .iter()
            .map(|t| t.to_string())
            .collect::<Vec<_>>()
            .join("|");
        let query = params(&[
            ("page", json!(page)),
            ("include_adult", json!(false)),
            ("with_release_type", json!(joined)),
            ("release_date.gte", json!(begin)),
            ("release_date.lte", json!(end)),
            ("sort_by", json!("popularity.desc")),
        ]);
        let data = self.get("/discover/movie", query, MINUTES_15).await?;

        let results: Vec<Value> = data
            .get("results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let checks = results.iter().map(|raw| {
            let this = self.clone();
            let types = types.clone();
            let (begin, end) = (begin.clone(), end.clone());
            async move {
                let dates = this
                    .get(
                        &format!("/movie/{}/release_dates", string(raw.get("id"))),
                        Map::new(),
                        DAY,
                    )
                    .await?;
                let mut matching: Vec<String> = dates
                    .get("results")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .flat_map(|country| {
                        country
                            .get("release_dates")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default()
                    })
                    .filter(|r| {
                        r.get("type")
                            .and_then(Value::as_f64)
                            .map(|t| types.iter().any(|x| *x as f64 == t))
                            .unwrap_or(false)
                    })
                    .map(|r| valid_date(r.get("release_date")))
                    .filter(|d| !d.is_empty() && *d >= begin && *d <= end)
                    .collect();
                matching.sort();
                let primary = valid_date(raw.get("release_date"));
                if matching.is_empty() {
                    return Ok(None);
                }
                let mut copy = raw.as_object().cloned().unwrap_or_default();
                let date = if !primary.is_empty() && primary <= end {
                    primary
                } else {
                    matching[0].clone()
                };
                copy.insert("release_date".into(), json!(date));
                Ok::<_, Failure>(normalize(&Value::Object(copy), "movie", &end))
            }
        });
        let outcomes = futures::future::join_all(checks).await;
        let incomplete = outcomes.iter().any(Result::is_err);
        let items: Vec<Title> = outcomes
            .into_iter()
            .filter_map(|r| r.ok().flatten())
            .collect();
        Ok(json!({
            "items": titles(&items),
            "hasMore": has_more_pages(&data, page),
            "stale": truthy(data.get("stale")),
            "warning": if incomplete { json!("Some release dates could not be checked. Retry to refresh this row.") } else { Value::Null },
        }))
    }

    fn liked_titles(&self) -> Result<Vec<Title>, Failure> {
        let date = self.today();
        Ok(self
            .store
            .list()?
            .iter()
            .filter_map(|item| normalize(&Value::Object(item.clone()), s(item, "mediaType"), &date))
            .collect())
    }

    async fn starter(self: &Arc<Self>, media: &str) -> Result<Value, Failure> {
        let mut data = obj(self
            .mixed("/movie/popular", "/tv/popular", media, 1, &Map::new())
            .await?);
        data.insert("starter".into(), json!(true));
        Ok(Value::Object(data))
    }

    async fn recommendations(self: &Arc<Self>, media: &str) -> Result<Value, Failure> {
        let likes = self.liked_titles()?;
        if likes.is_empty() {
            return self.starter(media).await;
        }
        let seeds: Vec<Title> = likes
            .iter()
            .filter(|t| media == "all" || s(t, "mediaType") == media)
            .take(10)
            .cloned()
            .collect();
        if seeds.is_empty() {
            return self.starter(media).await;
        }
        let liked: HashSet<String> = likes.iter().map(key_of).collect();
        let mut pool: IndexMap<String, (Title, Vec<String>)> = IndexMap::new();
        let mut failures = 0;
        fn add(
            pool: &mut IndexMap<String, (Title, Vec<String>)>,
            items: Vec<Title>,
            seed: Option<&str>,
        ) {
            for item in items {
                let entry = pool
                    .entry(key_of(&item))
                    .or_insert_with(|| (item.clone(), Vec::new()));
                if let Some(seed) = seed {
                    if !entry.1.iter().any(|s| s == seed) {
                        entry.1.push(seed.to_string());
                    }
                }
            }
        }
        let lookups = seeds.iter().map(|seed| {
            let this = self.clone();
            let liked = liked.clone();
            let seed = seed.clone();
            async move {
                let kind = s(&seed, "mediaType").to_string();
                let base = format!("/{}/{}", kind, string(seed.get("id")));
                let mut found = items_of(
                    &this
                        .list(&format!("{base}/recommendations"), &kind, 1, &Map::new())
                        .await?,
                );
                if found
                    .iter()
                    .filter(|item| !liked.contains(&key_of(item)))
                    .count()
                    < 20
                {
                    let similar = this
                        .list(&format!("{base}/similar"), &kind, 1, &Map::new())
                        .await;
                    match similar {
                        Ok(similar) => found.extend(items_of(&similar)),

                        Err(_) => return Ok::<_, Failure>((key_of(&seed), found, false)),
                    }
                }
                Ok((key_of(&seed), found, true))
            }
        });
        for outcome in futures::future::join_all(lookups).await {
            match outcome {
                Ok((seed, items, complete)) => {
                    add(&mut pool, items, Some(&seed));
                    if !complete {
                        failures += 1;
                    }
                }
                Err(_) => failures += 1,
            }
        }
        if pool.keys().filter(|key| !liked.contains(*key)).count() < 40 {
            for kind in ["movie", "tv"] {
                if media != "all" && media != kind {
                    continue;
                }
                let mut counts: IndexMap<String, usize> = IndexMap::new();
                for title in likes.iter().filter(|t| s(t, "mediaType") == kind) {
                    for id in title
                        .get("genres")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        *counts.entry(string(Some(id))).or_default() += 1;
                    }
                }
                let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
                ranked.sort_by_key(|g| std::cmp::Reverse(g.1));
                let genres: Vec<String> = ranked.into_iter().take(3).map(|(id, _)| id).collect();
                if genres.is_empty() {
                    continue;
                }
                let date_key = if kind == "tv" {
                    "first_air_date.lte"
                } else {
                    "primary_release_date.lte"
                };
                let query = params(&[
                    ("include_adult", json!(false)),
                    ("with_genres", json!(genres.join("|"))),
                    ("sort_by", json!("popularity.desc")),
                    (date_key, json!(self.today())),
                ]);
                match self
                    .list(&format!("/discover/{kind}"), kind, 1, &query)
                    .await
                {
                    Ok(data) => add(&mut pool, items_of(&data), None),
                    Err(_) => failures += 1,
                }
            }
        }
        let candidates: Vec<Title> = pool
            .into_values()
            .map(|(mut item, seeds)| {
                item.insert("matches".into(), json!(seeds.len()));
                item
            })
            .collect();
        let items: Vec<Title> = rank_recommendations(candidates, &likes)
            .into_iter()
            .filter(|item| media == "all" || s(item, "mediaType") == media)
            .collect();
        if items.is_empty() && failures > 0 {
            return Err(Failure::new(
                503,
                "Recommendations are temporarily unavailable. Please retry.",
            ));
        }
        Ok(json!({
            "items": titles(&items),
            "starter": false,
            "warning": if failures > 0 { json!("Some recommendations could not be refreshed.") } else { Value::Null },
        }))
    }

    fn recommendations_cached(
        self: &Arc<Self>,
        media: &str,
    ) -> BoxFuture<'static, Result<Value, Failure>> {
        let this = self.clone();
        let media = media.to_string();
        async move {
            let key = format!(
                "recommendations:{media}:{}:{}",
                this.revision(),
                this.today()
            );
            let inner = this.clone();
            let m = media.clone();
            this.cached(
                key,
                MINUTES_15,
                async move { inner.recommendations(&m).await }.boxed(),
            )
            .await
        }
        .boxed()
    }

    pub async fn row(
        self: &Arc<Self>,
        name: &str,
        media: &str,
        page: f64,
    ) -> Result<Value, Failure> {
        if !ROWS.contains(&name)
            || !MEDIA.contains(&media)
            || !page.is_finite()
            || page != page.trunc()
            || !(1.0..=500.0).contains(&page)
        {
            return Err(Failure::new(400, "Invalid Discovery row."));
        }
        let page = page as i64;
        let personal = name == "for-you" || name == "likes";
        let key = format!(
            "row:{name}:{media}:{page}:{}:{}",
            self.today(),
            if personal { self.revision() } else { 0 }
        );
        let this = self.clone();
        let (name, media) = (name.to_string(), media.to_string());
        let work = async move {
            let empty = Map::new();
            let data = match name.as_str() {
                "digital" | "cinema" | "popular-movies" if media == "tv" => {
                    json!({ "items": [], "hasMore": false })
                }
                "new-tv" | "popular-tv" if media == "movie" => {
                    json!({ "items": [], "hasMore": false })
                }
                "likes" => {
                    let all: Vec<Title> = this
                        .watchlist(this.store.list()?)
                        .into_iter()
                        .filter(|item| media == "all" || s(item, "mediaType") == media)
                        .collect();
                    let (items, more) = paginate(&all, page);
                    json!({ "items": titles(&items), "hasMore": more })
                }
                "for-you" => {
                    let data = this.recommendations_cached(&media).await?;
                    let (items, more) = paginate(&items_of(&data), page);
                    let mut data = obj(data);
                    data.insert("items".into(), titles(&items));
                    data.insert("hasMore".into(), json!(more));
                    Value::Object(data)
                }
                "trending" => {
                    this.mixed(
                        "/trending/movie/week",
                        "/trending/tv/week",
                        &media,
                        page,
                        &empty,
                    )
                    .await?
                }
                "top-rated" => {
                    this.mixed("/movie/top_rated", "/tv/top_rated", &media, page, &empty)
                        .await?
                }
                "digital" | "cinema" => this.releases(&name, page).await?,
                "new-tv" => {
                    let query = params(&[
                        ("first_air_date.gte", json!(this.days_ago(90))),
                        ("first_air_date.lte", json!(this.today())),
                        ("include_null_first_air_dates", json!(false)),
                        ("include_adult", json!(false)),
                        ("sort_by", json!("popularity.desc")),
                    ]);
                    this.list("/discover/tv", "tv", page, &query).await?
                }
                "popular-movies" => this.list("/movie/popular", "movie", page, &empty).await?,

                _ => this.list("/tv/popular", "tv", page, &empty).await?,
            };
            let has_more = truthy(data.get("hasMore"));
            let items = unique(items_of(&data));
            let mut out = obj(data);
            out.insert("items".into(), titles(&items));
            out.insert("page".into(), json!(page));
            out.insert(
                "nextPage".into(),
                if has_more {
                    json!(page + 1)
                } else {
                    Value::Null
                },
            );
            Ok(Value::Object(out))
        }
        .boxed();
        self.cached(key, MINUTES_15, work).await
    }

    pub async fn for_you(self: &Arc<Self>, media: &str) -> Result<Value, Failure> {
        Self::check_feed(media, 1.0)?;
        let key = format!("feed-personal:{media}:{}:{}", self.revision(), self.today());
        let this = self.clone();
        let m = media.to_string();
        let work = async move {
            let data = this.recommendations(&m).await?;

            let score = |t: &Title| f(t, "matches") * (1.0 + f(t, "rating") / 10.0);
            let mut ranked: Vec<Title> = items_of(&data)
                .into_iter()
                .filter(|t| m == "all" || s(t, "mediaType") == m)
                .collect();
            let mut data = obj(data);
            ranked.sort_by(|a, b| {
                ord(score(b) - score(a))
                    .then(ord(f(b, "affinity") - f(a, "affinity")))
                    .then(ord(f(b, "popularity") - f(a, "popularity")))
            });
            ranked.truncate(60);
            let mut sample = shuffle(ranked);
            sample.truncate(24);
            data.insert("items".into(), titles(&sample));
            Ok(Value::Object(data))
        }
        .boxed();
        self.cached(key, MINUTES_15, work).await
    }
}
