use super::matching::{self, Episode};
use super::Shared;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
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

pub(crate) fn episodes_fit(detail: &Value, episodes: &[Episode]) -> bool {
    let mut numbered = episodes.iter().filter(|ep| ep.episode > 0).peekable();
    numbered.peek().is_some()
        && seasons(detail).is_some_and(|counts| {
            numbered.all(|ep| {
                counts
                    .get(&ep.season)
                    .is_some_and(|count| ep.episode <= *count)
            })
        })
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
    let mut seen = HashSet::new();
    for row in &listing.items {
        let Ok(item) = super::safety::normalize_item(row, cid) else {
            continue;
        };
        if item.is_folder || !matching::video(&item.name) {
            continue;
        }
        if let Some(ep) = matching::episode(&item.name, &format!("{folder}/{}", item.name)) {
            if seen.insert(ep) {
                found.push(ep);
            }
        }
    }
    Some(found)
}

#[test]
fn folder_posters_need_a_single_episode_and_matching_season() {
    let ep = matching::episode("第4集.mkv", "Season 1/第 2 季/第4集.mkv").unwrap();
    assert_eq!((ep.season, ep.episode), (2, 4));
    assert_eq!(matching::episode("04.mkv", "S02/04.mkv"), Some(ep));
    assert!(matching::episode("E04.mkv", "E04.mkv").is_none());
    assert!(matching::episode("S02E04-E05.mkv", "S02").is_none());
    let detail = serde_json::json!({"seasons":[{"season_number":2,"episode_count":4}]});
    assert!(episodes_fit(&detail, &[ep]));
    for n in [0, 5] {
        assert!(!episodes_fit(&detail, &[Episode { episode: n, ..ep }]));
    }
}
