use super::matching::{self, Episode, Identity};
use super::Shared;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::time::Duration;

const REQUEST: Duration = Duration::from_secs(8);
const BUDGET: Duration = Duration::from_secs(15);
const MAX_OTHERS: usize = 5;

fn seasons(detail: &Value) -> Option<BTreeMap<u32, u32>> {
    let counts: BTreeMap<u32, u32> = detail["seasons"]
        .as_array()?
        .iter()
        .filter_map(|season| {
            Some((
                u32::try_from(season["season_number"].as_u64()?).ok()?,
                u32::try_from(season["episode_count"].as_u64()?).ok()?,
            ))
        })
        .collect();
    (!counts.is_empty()).then_some(counts)
}

fn fits(seasons: &BTreeMap<u32, u32>, episodes: &[Episode]) -> bool {
    episodes.iter().all(|ep| {
        seasons
            .get(&ep.season)
            .is_some_and(|count| ep.episode <= *count)
    })
}

pub(crate) fn episodes_fit(detail: &Value, episodes: &[Episode]) -> bool {
    let numbered: Vec<Episode> = episodes
        .iter()
        .filter(|ep| ep.episode > 0)
        .cloned()
        .collect();
    !numbered.is_empty() && seasons(detail).is_some_and(|seasons| fits(&seasons, &numbered))
}

pub(crate) async fn folder_episodes(
    engine: &Shared,
    cid: &str,
    folder: &str,
) -> Option<Vec<Episode>> {
    let cloud = super::cloud::cloud(engine);
    let auth = cloud
        .read_latest(&super::Ctx::default())
        .await
        .ok()
        .filter(|auth| auth.ok())?;
    let ctx = super::Ctx {
        owner: Some(auth.session.clone()),
    };
    let listing = tokio::time::timeout(
        REQUEST,
        cloud.list_folder_items(&ctx, auth.header(), cid, None, Some(2)),
    )
    .await
    .ok()?
    .ok()?;
    let mut found = Vec::new();
    for row in &listing.items {
        let Ok(item) = super::safety::normalize_item(row, cid) else {
            continue;
        };
        if item.is_folder || !matching::video(&item.name) {
            continue;
        }
        if let Ok(Some(ep)) = matching::episode(&item.name, &format!("{folder}/{}", item.name)) {
            if !found.contains(&ep) {
                found.push(ep);
            }
        }
    }
    Some(found)
}

fn first_aired(show: &Value) -> Option<u32> {
    show["first_air_date"].as_str()?.get(..4)?.parse().ok()
}

async fn get(engine: &Shared, path: &str, params: Map<String, Value>) -> Option<Value> {
    super::super::tmdb::tmdb_get(engine, path, &params, REQUEST)
        .await
        .filter(Value::is_object)
}

pub(super) async fn fitting(
    engine: &Shared,
    identity: &Identity,
    episodes: &[Episode],
) -> Option<Identity> {
    let episodes: Vec<Episode> = episodes
        .iter()
        .filter(|ep| ep.episode > 0)
        .cloned()
        .collect();
    if identity.media_type != "tv"
        || matching::norm(&identity.title).is_empty()
        || episodes.is_empty()
    {
        return None;
    }
    tokio::time::timeout(BUDGET, async {
        if let Some(id) = identity.tmdb_id {
            let saved = get(engine, &format!("/tv/{id}"), Map::new()).await?;
            if seasons(&saved).is_some_and(|s| fits(&s, &episodes)) {
                return None;
            }
        }
        let mut query = Map::new();
        query.insert("query".into(), json!(identity.title));
        let found = get(engine, "/search/tv", query).await?;
        let others: Vec<&Value> = found["results"]
            .as_array()?
            .iter()
            .filter(|show| {
                show["id"]
                    .as_u64()
                    .is_some_and(|id| id > 0 && Some(id) != identity.tmdb_id)
            })
            .filter(|show| {
                ["name", "original_name"]
                    .iter()
                    .filter_map(|key| show[*key].as_str())
                    .any(|name| matching::norm(name) == matching::norm(&identity.title))
            })
            .filter(|show| {
                identity.tmdb_id.is_some()
                    || identity.year.is_none()
                    || first_aired(show) == identity.year
            })
            .take(MAX_OTHERS)
            .collect();
        let mut fitting = Vec::new();
        for show in others {
            let id = show["id"].as_u64()?;

            let detail = get(engine, &format!("/tv/{id}"), Map::new()).await?;
            if seasons(&detail).is_some_and(|s| fits(&s, &episodes)) {
                fitting.push(Identity {
                    title: detail["name"]
                        .as_str()
                        .filter(|name| !name.trim().is_empty())
                        .unwrap_or(&identity.title)
                        .to_string(),
                    year: first_aired(&detail).or_else(|| first_aired(show)),
                    media_type: "tv".into(),
                    tmdb_id: Some(id),
                });
            }
        }
        (fitting.len() == 1).then(|| fitting.remove(0))
    })
    .await
    .ok()
    .flatten()
}
