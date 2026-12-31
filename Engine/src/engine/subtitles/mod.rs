//! Legacy 115 metadata is read-only on iOS. Inspect previously organized
//! downloads and saved identities without starting jobs or moving any files.
mod matching;
mod provider;
mod shows;

use super::{
    cloud::{self, safety, Ctx},
    Shared,
};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(crate) use matching::{Episode, Identity};
pub(crate) use provider::validate_account;
pub(crate) use shows::{episodes_fit, folder_episodes};

const KEY: &str = "english_subtitles_v1";

// Read only the legacy fields used by Cloud. Never serialize this projection
// back to the store, since desktop/mobile versions may know additional fields.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Folder {
    file_id: String,
    complete: bool,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Save {
    account: String,
    hash: String,
    parent: String,
    name: String,
    root_id: String,
    identity: Identity,
    state: String,
    folder: Option<Folder>,
}

#[derive(Deserialize)]
struct Store {
    version: u32,
    saves: Vec<Save>,
}

async fn load(engine: &Shared) -> Result<Store, String> {
    let Some(raw) = engine.db.get_setting(KEY).await? else {
        return Ok(Store {
            version: 1,
            saves: vec![],
        });
    };
    let store: Store = serde_json::from_str(&raw).map_err(|_| {
        "The saved Cloud records are unreadable and have been preserved.".to_string()
    })?;
    if store.version != 1 {
        return Err("The saved Cloud records use an unsupported version.".into());
    }
    Ok(store)
}

pub(crate) fn account(auth: &cloud::session::Auth) -> Result<String, String> {
    let uid = auth
        .cookies
        .cookies
        .get("UID")
        .and_then(Value::as_str)
        .and_then(|u| u.split('_').next())
        .filter(|u| !u.is_empty() && u.bytes().all(|b| b.is_ascii_digit()))
        .ok_or("115 account identity is unavailable.")?;
    Ok(hex::encode(Sha256::digest(uid.as_bytes())))
}

pub(crate) async fn saved_poster_identity(
    engine: &Shared,
    root: &str,
    name: &str,
) -> Result<Option<(Identity, String)>, String> {
    let cloud = cloud::cloud(engine);
    let auth = cloud
        .read_latest(&Ctx::default())
        .await
        .map_err(|e| e.message)?;
    if !auth.ok() {
        return Ok(None);
    }
    let owner = account(&auth)?;
    let store = load(engine).await?;
    let mut found: Option<Identity> = None;
    for save in store
        .saves
        .into_iter()
        .filter(|save| save.account == owner && save.root_id == root && save.name == name)
    {
        let identity = save.identity;
        if !matches!(identity.media_type.as_str(), "movie" | "tv")
            || !identity
                .tmdb_id
                .is_some_and(|id| id > 0 && id < 10_000_000_000)
        {
            continue;
        }
        if found.as_ref().is_some_and(|old| {
            old.media_type != identity.media_type || old.tmdb_id != identity.tmdb_id
        }) {
            return Ok(None);
        }
        found = Some(identity);
    }
    if cloud.current_session().as_ref() != Some(&auth.session) {
        return Err("Cloud account changed.".into());
    }
    Ok(found.map(|identity| (identity, auth.session)))
}

pub async fn organized_download_root(
    engine: &Shared,
    ctx: &Ctx,
    hash: &str,
    parent: &str,
    file_id: &str,
) -> Result<Option<String>, String> {
    let cloud = cloud::cloud(engine);
    let auth = cloud.read_latest(ctx).await.map_err(|e| e.message)?;
    let owner = account(&auth)?;
    let store = load(engine).await?;
    let job = store.saves.iter().rev().find(|save| {
        save.account == owner
            && save.hash == hash
            && save.parent == parent
            && save
                .folder
                .as_ref()
                .is_some_and(|folder| folder.file_id == file_id)
    });
    let Some(job) = job else { return Ok(None) };
    if !job.folder.as_ref().unwrap().complete || job.root_id.is_empty() {
        if terminal(&job.state) {
            return Ok(None);
        }
        return Err("The original 115 folder change could not be confirmed. Check the file in 115 before saving again.".into());
    }
    Ok(Some(job.root_id.clone()))
}

pub async fn recycled_download_hashes(
    engine: &Shared,
    ctx: &Ctx,
    parent: &str,
    root_id: &str,
) -> Result<Vec<String>, String> {
    let auth = cloud::cloud(engine)
        .read_latest(ctx)
        .await
        .map_err(|e| e.message)?;
    let owner = account(&auth)?;
    let store = load(engine).await?;
    let jobs = store
        .saves
        .iter()
        .filter(|save| save.account == owner && save.parent == parent);
    if jobs.clone().any(|save| {
        !terminal(&save.state) && save.folder.as_ref().is_some_and(|folder| !folder.complete)
    }) {
        return Err(
            "The original folder change could not be confirmed. Check the file in 115.".into(),
        );
    }
    Ok(jobs
        .filter(|save| save.root_id == root_id && !save.hash.is_empty())
        .map(|save| save.hash.clone())
        .collect())
}

fn terminal(state: &str) -> bool {
    [
        "uploaded",
        "existing",
        "needs_review",
        "missing",
        "skipped",
        "cancelled",
        "absent",
    ]
    .contains(&state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::fixture;

    #[tokio::test]
    async fn preserves_unrecognized_job_fields_and_refuses_unreadable_roots() {
        let engine = fixture::engine().await;
        let raw = r#"{"version":1,"saves":[{"account":"a","rootId":"folder","folder":{"fileId":"file","complete":true},"identity":{"title":"Example","mediaType":"movie","tmdbId":17},"videos":[{"queue":"private"}]}]}"#;
        engine.db.save_setting(KEY, raw).await.unwrap();
        let snapshot = load(&engine).await.unwrap();
        assert_eq!(snapshot.saves[0].root_id, "folder");
        let folder = snapshot.saves[0].folder.as_ref().unwrap();
        assert_eq!(folder.file_id, "file");
        assert!(folder.complete);
        assert_eq!(snapshot.saves[0].identity.tmdb_id, Some(17));
        assert_eq!(
            engine.db.get_setting(KEY).await.unwrap().as_deref(),
            Some(raw)
        );
        for invalid in ["{", r#"{"version":2,"saves":[]}"#] {
            engine.db.save_setting(KEY, invalid).await.unwrap();
            assert!(load(&engine).await.is_err());
            assert_eq!(
                engine.db.get_setting(KEY).await.unwrap().as_deref(),
                Some(invalid)
            );
        }
        fixture::close(engine).await;
    }
}
