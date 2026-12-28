use super::*;

const BADGE_BATCH: usize = 50;
const HYDRATE_LIMIT: usize = 2;
const ERROR_TTL: i64 = 60_000;

fn snapshot_key(kind: &str, id: i64) -> String {
    format!("likes-series-v1:{kind}:{id}")
}

fn announcement_arrived(series: &Value, today: &str) -> bool {
    series["announcedNextSeason"]["airDate"]
        .as_str()
        .is_some_and(|date| !date.is_empty() && date <= today)
}

fn has_part_ratings(value: &Value) -> bool {
    value["parts"]
        .as_array()
        .is_some_and(|parts| parts.iter().all(|p| p.get("rating").is_some()))
}

fn episode(raw: &Value) -> Value {
    if !raw.is_object() {
        return Value::Null;
    }
    json!({"id":raw["id"], "name":string_or(&[raw.get("name")]),
        "seasonNumber":raw["season_number"], "episodeNumber":raw["episode_number"],
        "airDate":valid_date(raw.get("air_date"))})
}

fn build_series(
    kind: &str,
    id: i64,
    raw: &Value,
    collection: Option<&Value>,
    today: &str,
) -> Result<Value, Failure> {
    let mut out = json!({"id":id,"mediaType":kind,"state":"none","collection":null,"parts":[],
        "seasons":[],"showStatus":null,"nextEpisodeToAir":null,"announcedNextSeason":null,
        "stale":truthy(raw.get("stale")) || collection.is_some_and(|c| truthy(c.get("stale"))) });
    if kind == "movie" {
        if let Some(collection) = collection {
            let parts = collection["parts"]
                .as_array()
                .ok_or_else(|| Failure::new(502, "TMDB sent invalid series data. Try again."))?;
            let mut parts: Vec<Value> = parts.iter().filter_map(|p| {
                let title = normalize_watchlist(p,"movie",today)?;
                Some(json!({"id":title["id"],"title":title["title"],"releaseDate":title["releaseDate"],
                    "posterPath":title["posterPath"],"rating":title["rating"],"status":title["releaseStatus"],"isCurrent":title["id"]==id,"isLiked":false}))
            }).collect();
            parts.sort_by(|a, b| {
                let (a_date, b_date) = (
                    a["releaseDate"].as_str().unwrap_or(""),
                    b["releaseDate"].as_str().unwrap_or(""),
                );
                a_date
                    .is_empty()
                    .cmp(&b_date.is_empty())
                    .then(a_date.cmp(b_date))
                    .then(a["id"].as_i64().cmp(&b["id"].as_i64()))
            });
            let mut seen = HashSet::new();
            parts.retain(|p| seen.insert(p["id"].as_i64()));
            out["state"] = json!("ready");
            out["collection"] = json!({"id":collection["id"],"name":string_or(&[collection.get("name")]),"posterPath":artwork(collection.get("poster_path"))});
            out["parts"] = json!(parts);
        }
    } else {
        let seasons = raw["seasons"]
            .as_array()
            .ok_or_else(|| Failure::new(502, "TMDB sent invalid season data. Try again."))?;
        out["showStatus"] = json!(match raw["status"].as_str().unwrap_or("") {
            "Ended" => "ended",
            "Canceled" => "canceled",
            "Returning Series" | "In Production" | "Planned" | "Pilot" => "returning",
            _ => "unknown",
        });
        let mut seasons:Vec<Value>=seasons.iter().filter_map(|s| {
            let number=s["season_number"].as_i64().filter(|n|*n>0)?;
            Some(json!({"number":number,"name":string_or(&[s.get("name")]),"airDate":valid_date(s.get("air_date")),
                "episodeCount":s["episode_count"].as_u64().unwrap_or(0),"posterPath":artwork(s.get("poster_path"))}))
        }).collect();
        seasons.sort_by_key(|s| s["number"].as_i64());
        seasons.dedup_by_key(|s| s["number"].as_i64());
        let last = raw["last_episode_to_air"]["season_number"]
            .as_i64()
            .unwrap_or(0);
        let current = seasons
            .iter()
            .filter(|s| {
                let date = s["airDate"].as_str().unwrap_or("");
                !date.is_empty() && date <= today
            })
            .filter_map(|s| s["number"].as_i64())
            .max()
            .unwrap_or(0)
            .max(last);

        let next = episode(&raw["next_episode_to_air"]);
        let next_air = next["airDate"].as_str().unwrap_or("");
        let current = if !next_air.is_empty() && next_air <= today {
            current.max(next["seasonNumber"].as_i64().unwrap_or(0))
        } else {
            current
        };
        let next_number = next["seasonNumber"].as_i64().filter(|n| *n > current);
        let announced=seasons.iter().find(|s|s["number"].as_i64().is_some_and(|n|n>current)).cloned()
            .or_else(||next_number.map(|n|json!({"number":n,"name":format!("Season {n}"),"airDate":next["airDate"],"episodeCount":0,"posterPath":null})));
        let next_number = announced.as_ref().and_then(|s| s["number"].as_i64());
        seasons.retain(|s| {
            s["number"]
                .as_i64()
                .is_some_and(|n| n <= current || Some(n) == next_number)
        });
        if let Some(announced) = &announced {
            if !seasons.iter().any(|s| s["number"] == announced["number"]) {
                seasons.push(announced.clone());
            }
        }
        out["state"] = json!(if seasons.is_empty() { "none" } else { "ready" });
        out["seasons"] = json!(seasons);
        out["nextEpisodeToAir"] = next;
        out["announcedNextSeason"] = json!(announced);
    }
    Ok(out)
}

pub(super) fn announced_season(id: i64, raw: &Value, today: &str) -> Option<super::watch::Season> {
    let series = build_series("tv", id, raw, None, today).ok()?;
    let season = &series["announcedNextSeason"];
    Some(super::watch::Season {
        number: season["number"].as_i64()?,
        air_date: season["airDate"].as_str().unwrap_or("").to_string(),
    })
}

impl Service {
    async fn series_snapshot(&self, kind: &str, id: i64) -> Option<(i64, Value)> {
        let key = snapshot_key(kind, id);
        let resident = { self.cache.lock().get(&key) };
        if let Some((at, value)) = resident {
            return Some((at, value.as_ref().clone()));
        }
        let generation = self.generation.load(Ordering::SeqCst);
        let saved = self.disk.as_ref()?.metadata(key.clone()).await?;
        if saved.value["id"] != id || saved.value["mediaType"] != kind {
            return None;
        }
        if generation != self.generation.load(Ordering::SeqCst) {
            return None;
        }
        self.cache.lock().insert(
            key,
            saved.at,
            Arc::new(saved.value.clone()),
            json_size(&saved.value),
        );
        Some((saved.at, saved.value))
    }

    fn series_live_flags(&self, mut value: Value) -> Result<Value, Failure> {
        let liked = self.store.keys()?;
        if let Some(parts) = value["parts"].as_array_mut() {
            for part in parts {
                let date = part["releaseDate"].as_str().unwrap_or("").to_string();
                part["status"] = json!(release_status(&date, &self.today()));
                part["isLiked"] = json!(liked.contains(&format!("movie:{}", part["id"])));
            }
        }
        Ok(value)
    }

    pub async fn series(self: &Arc<Self>, kind: &str, id: f64) -> Result<Value, Failure> {
        let id = check_title(kind, id, "Invalid title.")?;
        let generation = self.generation.load(Ordering::SeqCst);
        let mut legacy = None;
        if let Some((at, value)) = self.series_snapshot(kind, id).await {
            if kind == "movie" && (0..DAY).contains(&self.now_ms().saturating_sub(at)) {
                if has_part_ratings(&value) {
                    return self.series_live_flags(value);
                }
                legacy = Some(value);
            }
        }
        match self.rebuild_series(kind, id, generation).await {
            Err(_) if legacy.is_some() => self.series_live_flags(legacy.unwrap_or_default()),
            result => result,
        }
    }

    async fn rebuild_series(
        self: &Arc<Self>,
        kind: &str,
        id: i64,
        generation: u64,
    ) -> Result<Value, Failure> {
        let endpoint = format!("/{kind}/{id}");
        let query = super::watch::detail_query(kind);
        let raw = self.get_mode(&endpoint, query.clone(), DAY, true).await?;

        let mut source_at = self
            .cache
            .lock()
            .get(&tmdb_cache_key(&endpoint, &query))
            .map(|(at, _)| at)
            .unwrap_or_else(|| self.now_ms());
        if raw["id"] != id || normalize_watchlist(&raw, kind, &self.today()).is_none() {
            return Err(Failure::new(404, "This title is unavailable."));
        }
        let collection = if kind == "movie" {
            match raw.get("belongs_to_collection") {
                None | Some(Value::Null) => None,
                Some(c) => {
                    let collection_id = c["id"].as_i64().filter(|n| *n > 0).ok_or_else(|| {
                        Failure::new(502, "TMDB sent invalid collection data. Try again.")
                    })?;
                    let endpoint = format!("/collection/{collection_id}");
                    let collection = self.get_mode(&endpoint, Map::new(), DAY, true).await?;
                    if let Some((at, _)) = self
                        .cache
                        .lock()
                        .get(&tmdb_cache_key(&endpoint, &Map::new()))
                    {
                        source_at = source_at.min(at);
                    }
                    Some(collection)
                }
            }
        } else {
            None
        };
        let value = build_series(kind, id, &raw, collection.as_ref(), &self.today())?;
        if !truthy(value.get("stale")) && generation == self.generation.load(Ordering::SeqCst) {
            let key = snapshot_key(kind, id);
            let at = source_at;
            self.cache
                .lock()
                .insert(key.clone(), at, Arc::new(value.clone()), json_size(&value));
            if let Some(disk) = &self.disk {
                disk.save_metadata(key, &value, at).await;
            }
        }
        self.series_live_flags(value)
    }

    pub async fn like_badges(self: &Arc<Self>, body: &Value) -> Result<Value, Failure> {
        let requested = body["titles"]
            .as_array()
            .filter(|a| a.len() <= BADGE_BATCH)
            .ok_or_else(|| Failure::new(400, "Provide at most 50 liked titles."))?;
        let liked = self.store.keys()?;
        let mut keys = Vec::new();
        let mut seen = HashSet::new();
        for title in requested {
            let kind = title["mediaType"].as_str().unwrap_or("");
            let id = check_title(kind, title["id"].as_f64().unwrap_or(0.0), "Invalid title.")?;
            if !liked.contains(&format!("{kind}:{id}")) {
                return Err(Failure::new(
                    400,
                    "Badge requests must refer to liked titles.",
                ));
            }
            if seen.insert((kind.to_string(), id)) {
                keys.push((kind.to_string(), id));
            }
        }
        let hydrate = body["hydrate"] == true;
        let permit = if hydrate {
            self.badge_queue.try_acquire().ok()
        } else {
            None
        };
        let busy = hydrate && permit.is_none();
        let mut hydrated = 0;
        let mut summaries = Vec::new();
        let likes = self.watchlist(self.store.list()?);
        for (kind, id) in keys {
            let mut saved = self.series_snapshot(&kind, id).await;
            let fresh = saved.as_ref().is_some_and(|(at, value)| {
                (0..DAY).contains(&self.now_ms().saturating_sub(*at))
                    && !(kind == "tv" && announcement_arrived(value, &self.today()))
            });
            let error_key = format!("badge-error:{kind}:{id}");
            let cached_error = { self.cache.lock().get(&error_key) };
            let mut error = cached_error
                .filter(|(at, _)| (0..ERROR_TTL).contains(&self.now_ms().saturating_sub(*at)));
            if !fresh && error.is_none() && permit.is_some() && hydrated < HYDRATE_LIMIT {
                hydrated += 1;
                match self.series(&kind, id as f64).await {
                    Ok(value) => {
                        let stale = truthy(value.get("stale"));
                        let snapshot_at = self
                            .series_snapshot(&kind, id)
                            .await
                            .map(|(at, _)| at)
                            .unwrap_or_else(|| self.now_ms());
                        saved = Some((
                            if stale {
                                self.now_ms() - DAY
                            } else {
                                snapshot_at
                            },
                            value,
                        ));
                        if stale {
                            let value = json!({"message":"Series could not be refreshed; showing cached data.","status":503});
                            let at = self.now_ms();
                            self.cache.lock().insert(
                                error_key,
                                at,
                                Arc::new(value.clone()),
                                json_size(&value),
                            );
                            error = Some((at, Arc::new(value)));
                        }
                    }
                    Err(failure) => {
                        let value = json!({"message":failure.message,"status":failure.status});
                        let at = self.now_ms();
                        self.cache.lock().insert(
                            error_key,
                            at,
                            Arc::new(value.clone()),
                            json_size(&value),
                        );
                        error = Some((at, Arc::new(value)));
                    }
                }
            }
            let title = likes
                .iter()
                .find(|t| s(t, "mediaType") == kind && t["id"] == id);
            let mut badges = Vec::new();
            if let Some(title) = title {
                match s(title,"releaseStatus") {
                    "upcoming-with-date"=>badges.push(json!({"kind":"coming","text":format!("Coming {}",s(title,"releaseDate")),"date":title["releaseDate"]})),
                    "announced-no-date"=>badges.push(json!({"kind":"announced","text":"Announced"})),_=>{}
                }
            }
            if let Some((_, series)) = &saved {
                if kind == "movie" {
                    let count = series["parts"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|p| p["id"] != id)
                        .count();
                    if count > 0 {
                        badges.push(json!({"kind":"more-in-series","text":format!("{count} more in series"),"count":count}));
                    }
                } else if series["announcedNextSeason"]["number"]
                    .as_i64()
                    .is_some_and(|n| n > 1)
                    && series["showStatus"] == "returning"
                    && !announcement_arrived(series, &self.today())
                {
                    badges.push(json!({"kind":"new-season","text":"New season coming","seasonNumber":series["announcedNextSeason"]["number"]}));
                }
            }
            let state = if error.is_some() {
                "error"
            } else {
                match &saved {
                    None => "missing",
                    Some((at, _)) if !(0..DAY).contains(&self.now_ms().saturating_sub(*at)) => {
                        "stale"
                    }
                    Some((_, value))
                        if kind == "tv" && announcement_arrived(value, &self.today()) =>
                    {
                        "stale"
                    }
                    _ => "ready",
                }
            };
            summaries.push(json!({"id":id,"mediaType":kind,"state":state,"badges":badges,
                "error":error.as_ref().map(|(_,v)|v.as_ref()),
                "retryAfterMs":error.as_ref().map(|(at,_)|ERROR_TTL.saturating_sub(self.now_ms().saturating_sub(*at))).unwrap_or(0)}));
        }
        Ok(json!({"summaries":summaries,"hydrated":hydrated,"busy":busy}))
    }
}
