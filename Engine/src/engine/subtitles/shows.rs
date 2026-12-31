use super::matching::{self, Episode};
use super::Shared;
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

const REQUEST: Duration = Duration::from_secs(8);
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
