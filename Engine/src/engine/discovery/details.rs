use super::{
    artwork, check_title, key_of, normalize_watchlist, params, titles, unique, Failure, Service,
    Title, DAY,
};
use crate::engine::jsv::{self, num, string, string_or, truthy};
use serde_json::{json, Map, Value};
use std::sync::Arc;

impl Service {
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
        out.insert("directorIDs".into(), raw[credits]["directorIDs"].clone());
        out.insert(
            "airedSeason".into(),
            raw["last_episode_to_air"]["season_number"].clone(),
        );
        out.insert("related".into(), titles(&related));
        out.insert("stale".into(), json!(truthy(raw.get("stale"))));
        if truthy(raw.get("cacheRefreshing")) {
            out.insert("refreshing".into(), json!(true));
        }
        Ok(Value::Object(out))
    }
}
