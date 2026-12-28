use super::{
    artwork, check_title, f, key_of, normalize, normalize_watchlist, ord, params, s, titles,
    unique, Failure, Service, Title, DAY,
};
use crate::engine::jsv::{self, num, slice16, string, string_or, truthy};
use indexmap::IndexMap;
use serde_json::{json, Map, Value};
use std::sync::Arc;

impl Service {
    pub async fn poster(self: &Arc<Self>, kind: &str, id: f64) -> Result<Value, Failure> {
        let id = check_title(kind, id, "Invalid title.")?;
        let raw = self.get(&format!("/{kind}/{id}"), Map::new(), DAY).await?;
        Ok(json!({ "posterPath": artwork(raw.get("poster_path")) }))
    }

    pub async fn details(self: &Arc<Self>, kind: &str, id: f64) -> Result<Value, Failure> {
        self.details_refresh(kind, id, false).await
    }

    pub async fn details_refresh(
        self: &Arc<Self>,
        kind: &str,
        id: f64,
        wait_fresh: bool,
    ) -> Result<Value, Failure> {
        let id = check_title(kind, id, "Invalid title.")?;
        let credits = if kind == "tv" {
            "aggregate_credits"
        } else {
            "credits"
        };
        let raw = self
            .get_mode(
                &format!("/{kind}/{id}"),
                params(&[(
                    "append_to_response",
                    json!(format!("{credits},recommendations,similar")),
                )]),
                DAY,
                wait_fresh,
            )
            .await?;
        let Some(title) = normalize_watchlist(&raw, kind, &self.today()) else {
            return Err(Failure::new(404, "This title is unavailable."));
        };
        let cast: Vec<Value> = raw
            .get(credits)
            .and_then(|c| c.get("cast"))
            .filter(|c| truthy(Some(c)))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .take(40)
            .map(|person| {
                let character = match person.get("character") {
                    Some(c) if truthy(Some(c)) => string(Some(c)),
                    _ => person
                        .get("roles")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .map(|r| match r.get("character") {
                            None | Some(Value::Null) => String::new(),
                            Some(c) => string(Some(c)),
                        })
                        .take(2)
                        .collect::<Vec<_>>()
                        .join(" / "),
                };
                let mut out = Map::new();
                if let Some(id) = person.get("id") {
                    out.insert("id".into(), id.clone());
                }
                out.insert("name".into(), json!(string_or(&[person.get("name")])));
                out.insert("character".into(), json!(character));
                out.insert("profilePath".into(), artwork(person.get("profile_path")));
                Value::Object(out)
            })
            .collect();
        let mut related_raw: Vec<Value> = raw
            .get("recommendations")
            .and_then(|r| r.get("results"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        related_raw.extend(
            raw.get("similar")
                .and_then(|r| r.get("results"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        );
        let own = key_of(&title);
        let related: Vec<Title> = unique(self.clean(Some(&Value::Array(related_raw)), kind))
            .into_iter()
            .filter(|item| key_of(item) != own)
            .take(40)
            .collect();
        let positive = |v: Option<&Value>| {
            let n = jsv::number(v);
            if n.is_nan() || n == 0.0 {
                Value::Null
            } else {
                num(n)
            }
        };
        let mut out = title;
        out.insert(
            "genreNames".into(),
            Value::Array(
                raw.get("genres")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|g| json!(string(g.get("name"))))
                    .collect(),
            ),
        );
        out.insert("runtime".into(), positive(raw.get("runtime")));
        out.insert("seasonCount".into(), positive(raw.get("number_of_seasons")));
        out.insert("cast".into(), Value::Array(cast));
        out.insert("related".into(), titles(&related));
        out.insert("stale".into(), json!(truthy(raw.get("stale"))));
        if truthy(raw.get("cacheRefreshing")) {
            out.insert("refreshing".into(), json!(true));
        }
        Ok(Value::Object(out))
    }

    pub async fn person(self: &Arc<Self>, id: f64) -> Result<Value, Failure> {
        self.person_refresh(id, false).await
    }

    pub async fn person_refresh(
        self: &Arc<Self>,
        id: f64,
        wait_fresh: bool,
    ) -> Result<Value, Failure> {
        if !jsv::is_safe_integer(id) || id < 1.0 {
            return Err(Failure::new(400, "Invalid actor."));
        }
        let id = id as i64;
        let raw = self
            .get_mode(
                &format!("/person/{id}"),
                params(&[("append_to_response", json!("combined_credits"))]),
                DAY,
                wait_fresh,
            )
            .await?;
        let name = slice16(jsv::trim(&string_or(&[raw.get("name")])), 500);
        if name.is_empty() {
            return Err(Failure::new(
                404,
                "This actor is no longer available on TMDB.",
            ));
        }

        let date = self.today();
        let mut credits: IndexMap<String, (Title, Vec<String>)> = IndexMap::new();
        for credit in raw
            .get("combined_credits")
            .and_then(|c| c.get("cast"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let media = match credit.get("media_type") {
                Some(Value::String(m)) => m.clone(),
                _ => String::new(),
            };
            let Some(title) = normalize(credit, &media, &date) else {
                continue;
            };
            let entry = credits
                .entry(key_of(&title))
                .or_insert_with(|| (title, Vec::new()));
            let character = slice16(jsv::trim(&string_or(&[credit.get("character")])), 500);
            if !character.is_empty() && !entry.1.contains(&character) {
                entry.1.push(character);
            }
        }
        let mut items: Vec<Title> = credits
            .into_values()
            .map(|(mut title, characters)| {
                title.insert("character".into(), json!(characters.join(" / ")));
                title
            })
            .collect();
        items.sort_by(|a, b| {
            s(b, "releaseDate")
                .cmp(s(a, "releaseDate"))
                .then(ord(f(b, "popularity") - f(a, "popularity")))
                .then_with(|| locale_compare(s(a, "title"), s(b, "title")))
                .then_with(|| key_of(a).cmp(&key_of(b)))
        });
        let mut out = json!({ "id": id, "name": name, "profilePath": artwork(raw.get("profile_path")), "items": titles(&items), "stale": truthy(raw.get("stale")) });
        if truthy(raw.get("cacheRefreshing")) {
            out["refreshing"] = json!(true);
        }
        Ok(out)
    }
}

fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| b.cmp(a))
}
