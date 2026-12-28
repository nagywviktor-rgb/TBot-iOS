use super::*;

fn title_row(target: &Value, media: &str) -> Value {
    json!({"title":target["title"], "otitle":target["sub_title"], "years":target["year"], "type":if media == "tv" {2} else {1}})
}

async fn suggested_title(
    client: &Client,
    queries: &[String],
    identity: &Value,
    signal: Option<&Signal>,
) -> CrawlResult<Vec<Value>> {
    let media = identity["mediaType"].as_str().unwrap_or("");
    let lists = map_limit(queries.to_vec(), 2, |q, _| async move {
        let req = Req::get(format!(
            "https://movie.douban.com/j/subject_suggest?q={}",
            encode_uri_component(&q)
        ))
        .route(Route::Direct)
        .timeout(2_000)
        .header("Referer", "https://movie.douban.com/");
        let response = runtime::race2(signal, None, (client.request)(req, signal.cloned())).await?;
        let data = response.data();
        let items = data
            .as_array()
            .filter(|_| response.status == 200)
            .ok_or_else(|| CrawlError::new("Douban suggestions unavailable."))?;
        let matches = items
            .iter()
            .filter(|item| {
                let row = title_row(item, media);
                item["type"] == "movie"
                    && (media == "tv" || !item.get("episode").is_some_and(truthy))
                    && jsv::number(item.get("year")) == jsv::number(identity.get("year"))
                    && matches_title(&row, Some(identity), &q)
            })
            .map(|item| json!({"target_type":media,"target":item}))
            .collect::<Vec<_>>();
        Ok((items.is_empty(), matches))
    })
    .await?;

    let list = if lists.iter().all(|(empty, _)| *empty) {
        mobile_matches(client, queries, identity, signal).await?
    } else {
        lists
            .into_iter()
            .flat_map(|(_, matches)| matches)
            .collect::<Vec<_>>()
    };
    let ids = list
        .iter()
        .map(|item| idcode(item["target"].get("id")))
        .collect::<HashSet<_>>();
    if ids.len() != 1 {
        return Err(CrawlError::new(
            "Douban movie suggestions were missing or ambiguous.",
        ));
    }
    if media == "tv" {
        return seasons(client, list, identity, signal).await;
    }
    Ok(list)
}

async fn mobile_matches(
    client: &Client,
    queries: &[String],
    identity: &Value,
    signal: Option<&Signal>,
) -> CrawlResult<Vec<Value>> {
    let media = identity["mediaType"].as_str().unwrap_or("");
    let lists = map_limit(queries.to_vec(), 2, |q, _| async move {
        let encoded = encode_uri_component(&q);
        let req = Req::get(format!(
            "https://m.douban.com/rexxar/api/v2/search/movie?q={encoded}&count=10"
        ))
        .route(Route::Direct)
        .timeout(2_000)
        .header(
            "Referer",
            format!("https://m.douban.com/search/?query={encoded}"),
        );
        let response = runtime::race2(signal, None, (client.request)(req, signal.cloned())).await?;
        let data = response.data();
        let banned = match data.get("banned") {
            None | Some(Value::Null) => false,
            Some(value) => value != "",
        };
        let items = data
            .get("items")
            .and_then(Value::as_array)
            .filter(|_| response.status == 200 && !banned && data.get("code").is_none())
            .ok_or_else(|| CrawlError::new("Douban mobile search unavailable."))?;
        let matches = items
            .iter()
            .filter(|item| item["target_type"] == media)
            .filter_map(|item| {
                let target = item.get("target").filter(|t| t.is_object())?;
                let id = idcode(target.get("id"));
                let row =
                    json!({"id":id,"title":target["title"],"sub_title":"","year":target["year"]});
                (crate::re!(r"^[0-9]+$").is_match(&id)
                    && jsv::number(row.get("year")) == jsv::number(identity.get("year"))
                    && matches_title(&title_row(&row, media), Some(identity), &q))
                .then(|| json!({"target_type":media,"target":row}))
            })
            .collect::<Vec<_>>();
        Ok(matches)
    })
    .await?;
    Ok(lists.into_iter().flatten().collect())
}

fn explicit_year(value: Option<&Value>) -> Option<i64> {
    let year = match value? {
        Value::Number(n) => n.as_i64()?,
        Value::String(s) if s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit()) => {
            s.parse().ok()?
        }
        _ => return None,
    };
    (1800..=9999).contains(&year).then_some(year)
}

fn latest_current_year() -> i64 {
    use chrono::Datelike;
    (chrono::Utc::now() + chrono::Duration::hours(14)).year() as i64
}

fn season_number(text: &str) -> Option<usize> {
    if let Some(c) = crate::re!(r"(?i)Season\s*([0-9]+)").captures(text) {
        return c[1].parse().ok();
    }
    let c = crate::re!(r"第([零一二三四五六七八九十两0-9]+)季").captures(text)?;
    if let Ok(n) = c[1].parse() {
        return Some(n);
    }
    let digit = |c| {
        "零一二三四五六七八九"
            .chars()
            .position(|d| d == c)
            .or(if c == '两' { Some(2) } else { None })
    };
    let s = &c[1];
    if let Some((t, u)) = s.split_once('十') {
        return Some(
            if t.is_empty() {
                1
            } else {
                digit(t.chars().next()?)?
            } * 10
                + if u.is_empty() {
                    0
                } else {
                    digit(u.chars().next()?)?
                },
        );
    }
    if s.chars().count() == 1 {
        return digit(s.chars().next()?);
    }
    None
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Aired {
    Yes,
    Later,
    Unknown,
}

fn aired(year: Option<i64>, this_year: i64) -> Aired {
    match year {
        Some(y) if y > this_year => Aired::Later,
        Some(_) => Aired::Yes,
        None => Aired::Unknown,
    }
}

fn tmdb_seasons(identity: &Value, this_year: i64) -> CrawlResult<HashMap<usize, Aired>> {
    let seasons = identity["seasons"]
        .as_array()
        .ok_or_else(|| CrawlError::new("No independent season list is available."))?
        .iter()
        .filter_map(|s| {
            let n = s["number"].as_u64().filter(|n| *n > 0)?;
            Some((n as usize, aired(explicit_year(s.get("year")), this_year)))
        })
        .collect::<HashMap<_, _>>();
    if seasons.is_empty() {
        return Err(CrawlError::new("No regular seasons are known."));
    }
    Ok(seasons)
}

async fn seasons(
    client: &Client,
    list: Vec<Value>,
    identity: &Value,
    signal: Option<&Signal>,
) -> CrawlResult<Vec<Value>> {
    let this_year = latest_current_year();
    tmdb_seasons(identity, this_year)?;
    let base = list[0]["target"].clone();
    let id = idcode(base.get("id"));
    if !crate::re!(r"^[0-9]+$").is_match(&id) {
        return Err(CrawlError::new("Invalid Douban title reference."));
    }
    let req = Req::get(format!(
        "https://m.douban.com/rexxar/api/v2/tv/{id}/seasons"
    ))
    .route(Route::Direct)
    .timeout(2_000)
    .header(
        "Referer",
        format!("https://m.douban.com/movie/subject/{id}/"),
    );
    let response = runtime::race2(signal, None, (client.request)(req, signal.cloned())).await?;
    let data = response.data();
    let others = data
        .as_array()
        .filter(|_| response.status == 200)
        .ok_or_else(|| CrawlError::new("Douban season list unavailable."))?;
    plan_seasons(list, others, identity, this_year)
}

fn plan_seasons(
    list: Vec<Value>,
    others: &[Value],
    identity: &Value,
    this_year: i64,
) -> CrawlResult<Vec<Value>> {
    let tmdb = tmdb_seasons(identity, this_year)?;
    let base = list[0]["target"].clone();
    let id = idcode(base.get("id"));
    if !crate::re!(r"^[0-9]+$").is_match(&id) {
        return Err(CrawlError::new("Invalid Douban title reference."));
    }
    let base_year = explicit_year(base.get("year"));
    if aired(base_year, this_year) == Aired::Later {
        return Err(CrawlError::new("The Douban title has not aired yet."));
    }
    let base_ordinal = season_number(base["title"].as_str().unwrap_or("")).unwrap_or(1);
    let mut numbers = HashMap::new();
    numbers.insert(base_ordinal, id.clone());
    let mut years = HashMap::from([(base_ordinal, base_year)]);
    let mut picked = list
        .into_iter()
        .map(|item| (base_ordinal, item))
        .collect::<Vec<_>>();
    for other in others {
        if other["type"] == "movie" {
            continue;
        }
        if other["type"] != "tv" {
            return Err(CrawlError::new("Unknown Douban season type."));
        }
        let name = other["title"].as_str().unwrap_or("");
        let prefix = strip_season(&format!(" {name}"));

        if !prefix.is_empty()
            && normalize(&prefix) != normalize(&strip_season(base["title"].as_str().unwrap_or("")))
        {
            if !matches_title(
                &title_row(other, "tv"),
                Some(identity),
                identity["title"].as_str().unwrap_or(""),
            ) {
                continue;
            }
        }
        let ordinal =
            season_number(name).ok_or_else(|| CrawlError::new("Unnumbered Douban season."))?;
        let other_id = idcode(other.get("id"));
        if !crate::re!(r"^[0-9]+$").is_match(&other_id) {
            return Err(CrawlError::new("Invalid Douban season reference."));
        }
        if let Some(prior) = numbers.insert(ordinal, other_id.clone()) {
            if prior != other_id {
                return Err(CrawlError::new("Ambiguous Douban seasons."));
            }
        }
        let year = explicit_year(other.get("year"));
        if years
            .insert(ordinal, year)
            .is_some_and(|prior| prior != year)
        {
            return Err(CrawlError::new("Conflicting Douban season dates."));
        }
        let mut target = other.clone();
        target["title"] = if prefix.is_empty() {
            json!(format!(
                "{} {name}",
                strip_season(base["title"].as_str().unwrap_or(""))
            ))
        } else {
            json!(name)
        };
        picked.push((ordinal, json!({"target_type":"tv","target":target})));
    }
    let douban = years
        .into_iter()
        .map(|(n, year)| (n, aired(year, this_year)))
        .collect::<HashMap<_, _>>();
    for n in douban.keys().chain(tmdb.keys()) {
        if matches!(
            (douban.get(n), tmdb.get(n)),
            (Some(Aired::Later), Some(Aired::Yes)) | (Some(Aired::Yes), Some(Aired::Later))
        ) {
            return Err(CrawlError::new(
                "Douban and TMDb disagree on whether a season has aired.",
            ));
        }
    }
    let later =
        |n: &usize| douban.get(n) == Some(&Aired::Later) || tmdb.get(n) == Some(&Aired::Later);
    let expected = tmdb
        .keys()
        .copied()
        .filter(|n| !later(n))
        .collect::<HashSet<_>>();
    numbers.retain(|n, _| !later(n));

    if numbers.is_empty()
        || numbers.len() > 50
        || !(1..=numbers.len()).all(|n| numbers.contains_key(&n))
        || numbers.values().collect::<HashSet<_>>().len() != numbers.len()
        || numbers.keys().copied().collect::<HashSet<_>>() != expected
    {
        return Err(CrawlError::new("Douban season list has gaps."));
    }
    Ok(picked
        .into_iter()
        .filter(|(n, _)| !later(n))
        .map(|(_, item)| item)
        .collect())
}

pub async fn try_rows(
    state: &AdapterState,
    queries: &[String],
    log: &Log,
    opts: &AdapterOpts,
) -> CrawlResult<Option<Vec<Row>>> {
    state.client.require_account()?;
    let signal = opts.signal.as_ref();
    cancellation_of(signal)?;
    #[cfg(any())]
    if std::env::var("TBOT_FILMPARSER_TITLE_BASELINE").as_deref() == Ok("1") {
        return Ok(None);
    }
    let Some(identity) = opts.identity.as_ref() else {
        return Ok(None);
    };
    let media = identity["mediaType"].as_str().unwrap_or("");
    let year = jsv::number(identity.get("year"));
    if !matches!(media, "movie" | "tv") || !year.is_finite() || year < 1800.0 || queries.is_empty()
    {
        return Ok(None);
    }

    let lookup = suggested_title(&state.client, queries, identity, signal);
    let list = match runtime::race2(signal, None, async {
        tokio::time::timeout(std::time::Duration::from_secs(2), lookup)
            .await
            .map_err(|_| CrawlError::new("Douban title lookup timed out."))?
    })
    .await
    {
        Ok(list) => list,
        Err(_) => {
            cancellation_of(signal)?;
            return Ok(None);
        }
    };
    let mut seen = HashSet::new();
    let mut wanted = Vec::new();
    for item in list {
        if item["target_type"] != media {
            return Ok(None);
        }
        let target = &item["target"];
        let id = idcode(target.get("id"));
        let candidate = title_row(target, media);
        if !crate::re!(r"^[0-9]+$").is_match(&id)
            || !queries
                .iter()
                .any(|q| matches_title(&candidate, Some(identity), q))
        {
            return Ok(None);
        }
        if seen.insert(id.clone()) {
            wanted.push(id);
        }
    }
    if wanted.is_empty() {
        return Ok(None);
    }
    let batches = map_limit(wanted, 2, |id, _| async move {
        let detail = state.client.detail(&id, signal).await?;

        let kind = if media == "tv" {2.0} else {1.0};
        let candidate = json!({"title":detail["title"],"alias":detail["alias"],"years":detail["year"],"type":detail["type"]});
        let actual_year = jsv::number(detail.get("year"));
        if idcode(detail.get("video_id")) != id || jsv::number(detail.get("type")) != kind
            || !actual_year.is_finite() || actual_year < 1800.0 || !queries.iter().any(|q| matches_title(&candidate, Some(identity), q)) {
            return Err(CrawlError::new("Filmparser did not confirm the Douban title."));
        }
        release_rows(&detail, Some(media)).await
    }).await;
    let rows: Vec<Row> = match batches {
        Ok(batches) => batches.into_iter().flatten().collect(),
        Err(error) => {
            cancellation_of(signal)?;
            if matches!(error.status, Some(401 | 403 | 429)) {
                return Err(error);
            }
            return Ok(None);
        }
    };

    if rows.is_empty() {
        return Ok(None);
    }
    cancellation_of(signal)?;
    if let Some(on_rows) = &opts.on_rows {
        on_rows(rows.clone()).await?;
    }
    cancellation_of(signal)?;
    opts.report(json!({"pagesFetched":0,"titleLookup":"douban","subjectsFetched":seen.len()}));
    log(&format!(
        "{FILMPARSER_SOURCE}: {} releases via {} confirmed Douban titles.",
        rows.len(),
        seen.len()
    ));
    Ok(Some(rows))
}
