use super::*;
use cloud::http::{form, Req};
use std::sync::atomic::{AtomicBool, Ordering};

const WRAP_GIVE_UP_MS: i64 = 15 * 60 * 1000;
const MAX_WRAP_CHECKS: u32 = 20;
const MAX_WRAP_REFUSALS: u32 = 3;

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Folder {
    file_id: String,
    file_name: String,
    file_size: f64,
    name: String,
    id: String,
    before_ids: Vec<String>,
    create_sent: bool,
    move_sent: bool,
    wait_since: i64,
    wait_attempts: u32,
    refusals: u32,
    pub complete: bool,
}
impl Folder {
    pub fn file_id(&self) -> &str {
        &self.file_id
    }
    pub(super) fn progress(&self) -> (&str, bool, bool, bool) {
        (&self.id, self.create_sent, self.move_sent, self.complete)
    }
    pub(super) fn in_flight(&self) -> bool {
        self.create_sent || self.move_sent
    }
    pub(super) fn reset_wait(&mut self) {
        self.wait_since = 0;
        self.wait_attempts = 0;
        self.refusals = 0;
    }
}

fn waiting(message: &str) -> Failure {
    Failure::new("waiting_video", message, 3)
}
fn waiting_backoff(message: &str, prior_checks: u32) -> Failure {
    let seconds = (3u64 << prior_checks.min(5)).min(60);
    Failure::new("waiting_video", message, seconds)
}
fn conflict(message: &str) -> Failure {
    Failure::new("needs_review", message, 0)
}

async fn confirm_pending(
    engine: &Shared,
    svc: &Service,
    save: &mut Save,
    folder: &mut Folder,
    waiting_message: &str,
    timeout_message: &str,
) -> Failure {
    if folder.wait_since == 0 {
        folder.wait_since = now();
    }
    let prior = folder.wait_attempts;
    folder.wait_attempts = folder.wait_attempts.saturating_add(1);
    save.folder = Some(folder.clone());
    let _ = checkpoint(engine, svc, save).await;
    if folder.wait_attempts >= MAX_WRAP_CHECKS
        || now().saturating_sub(folder.wait_since) >= WRAP_GIVE_UP_MS
    {
        conflict(timeout_message)
    } else {
        waiting_backoff(waiting_message, prior)
    }
}

async fn checkpoint(engine: &Shared, svc: &Service, save: &Save) -> Result<(), Failure> {
    update(engine, svc, save.clone())
        .await
        .map_err(|_| waiting("Could not persist the folder operation; no new write was started."))
}
async fn rollback_sent(
    engine: &Shared,
    svc: &Service,
    save: &Save,
    clear_create: bool,
    clear_move: bool,
    bump_refusal: bool,
) -> Result<(), Failure> {
    if update(engine, svc, save.clone()).await.is_ok() {
        return Ok(());
    }

    let _lock = svc.edits.lock().await;
    let mut store = load(engine).await.map_err(|_| {
        waiting("Could not persist the folder operation; no new write was started.")
    })?;
    if let Some(live) = store.saves.iter_mut().find(|s| s.id == save.id) {
        if let Some(folder) = live.folder.as_mut() {
            if !folder.complete {
                if clear_create {
                    folder.create_sent = false;
                }
                if clear_move {
                    folder.move_sent = false;
                }
                if bump_refusal {
                    folder.refusals = folder.refusals.saturating_add(1);
                }
            }
        }
        persist(engine, &store).await.map_err(|_| {
            waiting("Could not persist the folder operation; no new write was started.")
        })?;
    }
    Ok(())
}
fn same_file(item: &safety::Item, folder: &Folder) -> bool {
    !item.is_folder
        && item.id == folder.file_id
        && item.name == folder.file_name
        && item.size == folder.file_size
}

pub(super) async fn wrap(
    engine: &Shared,
    svc: &Service,
    cloud: &Arc<Cloud>,
    ctx: &Ctx,
    auth: &cloud::session::Auth,
    save: &mut Save,
    file: Option<safety::Item>,
    siblings: &[safety::Item],
) -> Result<safety::Item, Failure> {
    if save.folder.is_none() {
        let file = file.ok_or_else(|| conflict("The saved video could not be identified."))?;
        let stem = file
            .name
            .rsplit_once('.')
            .map(|(stem, _)| stem)
            .unwrap_or(&file.name)
            .trim();
        if stem.is_empty() {
            return Err(conflict("The video has no usable folder name."));
        }
        let stem: String = stem.chars().take(240).collect();
        let mut name = stem.clone();
        for suffix in 2..=20_001 {
            if !siblings.iter().any(|item| item.name == name) {
                break;
            }
            name = format!("{stem} ({suffix})");
        }
        if siblings.iter().any(|item| item.name == name) {
            return Err(conflict("No unused title folder name is available."));
        }
        save.folder = Some(Folder {
            file_id: file.id,
            file_name: file.name,
            file_size: file.size,
            name,
            before_ids: siblings.iter().map(|item| item.id.clone()).collect(),
            ..Default::default()
        });
        checkpoint(engine, svc, save).await?;
    }
    let mut folder = save.folder.clone().unwrap();
    if folder.complete && !folder.id.is_empty() {
        return siblings
            .iter()
            .find(|item| item.is_folder && item.id == folder.id)
            .cloned()
            .ok_or_else(|| conflict("The organized title folder is no longer in 115."));
    }
    let matches: Vec<_> = siblings
        .iter()
        .filter(|item| {
            item.is_folder
                && item.name == folder.name
                && (folder.id.is_empty() || item.id == folder.id)
                && !folder.before_ids.contains(&item.id)
        })
        .collect();
    if matches.len() > 1 {
        return Err(conflict("More than one new folder matches this save."));
    }
    let destination = if let Some(item) = matches.first() {
        (*item).clone()
    } else {
        if folder.create_sent {
            return Err(confirm_pending(
                engine,
                svc,
                save,
                &mut folder,
                "Confirming the new title folder in 115.",
                "115 did not confirm the new title folder. Refresh Cloud before trying again.",
            )
            .await);
        }

        if siblings
            .iter()
            .filter(|item| same_file(item, &folder))
            .count()
            != 1
        {
            return Err(conflict("The saved video changed before folder creation."));
        }
        if siblings.iter().any(|item| item.name == folder.name) {
            return Err(conflict(
                "The title folder name was taken; no files were moved.",
            ));
        }
        still_allowed(engine, svc, save).await?;
        let headers = cloud.headers(ctx, auth.header(), true)?;
        folder.create_sent = true;
        folder.wait_since = now();
        folder.wait_attempts = 0;
        save.folder = Some(folder.clone());
        checkpoint(engine, svc, save).await?;
        let sent = Arc::new(AtomicBool::new(false));
        let result = cloud
            .send(
                ctx,
                Req::post(
                    "https://webapi.115.com/files/add",
                    form(&[("pid", save.parent.clone()), ("cname", folder.name.clone())]),
                    12_000,
                )
                .headers(headers)
                .track_dispatch(sent.clone()),
            )
            .await;
        match result {
            Ok(response) if safety::successful(&response.data) => {
                let data = &response.data;
                let id = data.get("cid").or_else(|| data.get("file_id")).or_else(|| {
                    data.get("data")
                        .and_then(|data| data.get("cid").or_else(|| data.get("file_id")))
                });
                if let Ok(id) = safety::id(id, false) {
                    folder.id = id;
                }
                folder.refusals = 0;
                save.folder = Some(folder);
                checkpoint(engine, svc, save).await?;
                return Err(waiting("Preparing the title folder in 115."));
            }
            Ok(response)
                if response.data.is_object()
                    && response.data.get("state") == Some(&json!(false)) =>
            {
                folder.create_sent = false;
                folder.refusals = folder.refusals.saturating_add(1);
                let refused = folder.refusals >= MAX_WRAP_REFUSALS;
                save.folder = Some(folder);
                rollback_sent(engine, svc, save, true, false, true).await?;
                return Err(if refused {
                    conflict("115 refused to create the title folder.")
                } else {
                    Failure::new("retry", "115 refused folder creation; retrying later.", 60)
                });
            }
            Err(err) if !sent.load(Ordering::SeqCst) || err.rate_limited() => {
                folder.create_sent = false;
                save.folder = Some(folder);
                rollback_sent(engine, svc, save, true, false, false).await?;
                return Err(Failure::from(err));
            }
            _ => {
                save.folder = Some(folder);
                checkpoint(engine, svc, save).await?;

                return Err(waiting("Preparing the title folder in 115."));
            }
        }
    };
    folder.id = destination.id.clone();
    if folder.complete {
        return Ok(destination);
    }
    let listed = cloud
        .list_folder_items(ctx, auth.header(), &destination.id, None, Some(50))
        .await?;
    let children = listed
        .items
        .iter()
        .map(|row| safety::normalize_item(row, &destination.id))
        .collect::<Result<Vec<_>, _>>()?;
    let source = siblings
        .iter()
        .filter(|item| same_file(item, &folder))
        .count();
    let moved = children
        .iter()
        .filter(|item| same_file(item, &folder))
        .count();
    if source == 0 && moved == 1 {
        folder.complete = true;
        folder.reset_wait();
        save.root_id = destination.id.clone();
        save.name = destination.name.clone();
        save.folder = Some(folder);
        checkpoint(engine, svc, save).await?;
        return Ok(destination);
    }
    if folder.move_sent {
        return Err(confirm_pending(
            engine,
            svc,
            save,
            &mut folder,
            "Confirming the video move in 115.",
            "115 did not confirm the video move. Refresh Cloud before trying again.",
        )
        .await);
    }
    if source != 1 || !children.is_empty() {
        return Err(conflict(
            "The video or destination changed; no files were moved.",
        ));
    }
    still_allowed(engine, svc, save).await?;
    let headers = cloud.headers(ctx, auth.header(), true)?;
    folder.move_sent = true;
    folder.wait_since = now();
    folder.wait_attempts = 0;
    save.folder = Some(folder.clone());
    checkpoint(engine, svc, save).await?;
    let sent = Arc::new(AtomicBool::new(false));

    let policy = json!({folder.file_id.clone(): {"action":"keep_both"}}).to_string();
    let result = cloud
        .send(
            ctx,
            Req::post(
                "https://webapi.115.com/files/move",
                form(&[
                    ("fid[0]", folder.file_id.clone()),
                    ("pid", destination.id),
                    ("conflict_policy", policy),
                ]),
                12_000,
            )
            .headers(headers)
            .track_dispatch(sent.clone()),
        )
        .await;
    match result {
        Ok(response) if safety::successful(&response.data) => {
            folder.refusals = 0;
            save.folder = Some(folder);
            checkpoint(engine, svc, save).await?;
            Err(waiting("Finishing the title folder in 115."))
        }
        Ok(response)
            if response.data.is_object() && response.data.get("state") == Some(&json!(false)) =>
        {
            folder.move_sent = false;
            folder.refusals = folder.refusals.saturating_add(1);
            let refused = folder.refusals >= MAX_WRAP_REFUSALS;
            save.folder = Some(folder);
            rollback_sent(engine, svc, save, false, true, true).await?;
            Err(if refused {
                conflict("115 refused to move the video into its title folder.")
            } else {
                Failure::new("retry", "115 refused moving the video; retrying later.", 60)
            })
        }
        Err(err) if !sent.load(Ordering::SeqCst) || err.rate_limited() => {
            folder.move_sent = false;
            save.folder = Some(folder);
            rollback_sent(engine, svc, save, false, true, false).await?;
            Err(Failure::from(err))
        }
        _ => {
            save.folder = Some(folder);
            checkpoint(engine, svc, save).await?;

            Err(waiting("Finishing the title folder in 115."))
        }
    }
}
