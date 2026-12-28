use super::{CloudError, Now};
use futures::future::{BoxFuture, FutureExt, Shared};
use parking_lot::Mutex;
use serde_json::{json, Value};

use std::sync::Arc;

type Outcome = Result<Value, CloudError>;
type Pending = Shared<BoxFuture<'static, Outcome>>;

fn fail(message: &str) -> CloudError {
    CloudError::status(message, 409)
}

#[derive(Default)]
pub struct Receipt {
    pub id: String,
    pub owner: String,
    pub hash: String,
    pub state: String,
    pub ownership: String,
    pub parent_cid: String,
    pub task_fingerprint: Option<String>,
    pub task_delete_started: bool,
    pub at: i64,
    promise: Option<Pending>,
    cleanup: Option<Pending>,
    cancel_result: Option<Value>,
}

pub type Operation = Arc<Mutex<Receipt>>;

pub struct SaveOps {
    records: Mutex<Vec<(String, Operation)>>,
    now: Now,
    max_records: usize,
}

fn valid_id(id: &str) -> bool {
    (16..=80).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl SaveOps {
    pub fn new(now: Now, max_records: usize) -> Self {
        SaveOps {
            records: Mutex::new(Vec::new()),
            now,
            max_records,
        }
    }

    fn key(owner: &str, id: &str) -> String {
        format!("{owner}:{id}")
    }

    fn get(&self, owner: &str, id: &str, hash: &str) -> Result<Operation, CloudError> {
        let key = Self::key(owner, id);
        let records = self.records.lock();
        match records.iter().find(|(k, _)| *k == key) {
            Some((_, r)) if r.lock().hash == hash => Ok(r.clone()),
            _ => Err(fail(
                "This save could not be verified. Check Cloud before removing anything.",
            )),
        }
    }

    pub fn clear(&self) {
        self.records.lock().clear();
    }

    pub async fn submit<F>(
        &self,
        owner: &str,
        supplied: Option<String>,
        hash: &str,
        work: F,
    ) -> Outcome
    where
        F: FnOnce(Operation) -> BoxFuture<'static, Outcome> + Send + 'static,
    {
        let id = supplied.unwrap_or_else(super::session::random_uuid);
        if !valid_id(&id) {
            return Err(CloudError::status("Invalid save operation.", 400));
        }
        let pending = {
            let key = Self::key(owner, &id);

            let mut records = self.records.lock();
            if let Some((_, record)) = records.iter().find(|(k, _)| *k == key) {
                let record = record.lock();
                if record.hash != hash {
                    return Err(fail(
                        "This save could not be verified. Check Cloud before removing anything.",
                    ));
                }
                record.promise.clone()
            } else {
                let now = (self.now)();
                let mut blocked = false;
                records.retain(|(_, r)| {
                    let r = r.lock();
                    if ["duplicate", "rejected", "cancelled", "confirmed"]
                        .contains(&r.state.as_str())
                        && r.cleanup.is_none()
                        && now - r.at > 86_400_000
                    {
                        return false;
                    }
                    if r.owner == owner
                        && r.hash == hash
                        && ["preparing", "submitting", "uncertain", "cancelling"]
                            .contains(&r.state.as_str())
                    {
                        blocked = true;
                    }
                    true
                });
                if blocked {
                    return Err(fail("This release already has a save in progress or an unconfirmed save. Check Cloud before trying again."));
                }
                if records.len() >= self.max_records {
                    return Err(fail("Too many retained save operations. Check Cloud and restart the app before saving more."));
                }
                let record: Operation = Arc::new(Mutex::new(Receipt {
                    id: id.clone(),
                    owner: owner.into(),
                    hash: hash.into(),
                    state: "preparing".into(),
                    ownership: "unknown".into(),
                    at: now,
                    ..Default::default()
                }));
                records.push((key, record.clone()));
                let op = record.clone();
                let op_id = id.clone();
                let task = tokio::spawn(async move {
                    let result = work(op.clone()).await;
                    match result {
                        Ok(mut value) => {
                            if let Some(obj) = value.as_object_mut() {
                                obj.insert("operationId".into(), json!(op_id));
                            }
                            Ok(value)
                        }
                        Err(error) => {
                            let mut r = op.lock();
                            if r.state == "submitting" {
                                r.state = "uncertain".into();
                            } else if r.state == "preparing" {
                                r.state = "rejected".into();
                            }
                            Err(error)
                        }
                    }
                });
                let promise: Pending = async move {
                    task.await
                        .unwrap_or_else(|e| Err(CloudError::plain(e.to_string())))
                }
                .boxed()
                .shared();
                record.lock().promise = Some(promise.clone());
                Some(promise)
            }
        };
        match pending {
            Some(p) => p.await,
            None => Err(fail(
                "This save could not be verified. Check Cloud before removing anything.",
            )),
        }
    }

    pub async fn rollback<F>(&self, owner: &str, id: &str, hash: &str, work: F) -> Outcome
    where
        F: FnOnce(Operation) -> BoxFuture<'static, Outcome> + Send + 'static,
    {
        let record = self.get(owner, id, hash)?;
        let promise = record.lock().promise.clone();
        if let Some(p) = promise {
            let _ = p.await;
        }
        if !Arc::ptr_eq(&self.get(owner, id, hash)?, &record) {
            return Err(fail("The cloud session changed. Refresh Cloud."));
        }
        let pending = {
            let mut r = record.lock();
            if let Some(cleanup) = r.cleanup.clone() {
                cleanup
            } else if r.state == "cancelled" {
                return Ok(r.cancel_result.clone().unwrap_or(Value::Null));
            } else if r.state == "duplicate" || r.state == "rejected" {
                return Ok(json!({ "success": true, "cleanupUnneeded": true }));
            } else if r.state != "confirmed" || r.ownership != "created" {
                return Err(fail("115 did not confirm whether this save created a task. Cleanup is unconfirmed; check Cloud before removing anything."));
            } else {
                r.state = "cancelling".into();
                let op = record.clone();
                let task = tokio::spawn(async move {
                    let result = work(op.clone()).await;
                    let mut r = op.lock();
                    match &result {
                        Ok(value) => {
                            let success = super::jsv::truthy(value.get("success"));
                            let warning = super::jsv::truthy(value.get("warning"));

                            let stopped = value.get("taskCancelled") == Some(&json!(true));
                            r.state = if success && (!warning || stopped) {
                                "cancelled"
                            } else {
                                "confirmed"
                            }
                            .into();
                            if r.state == "cancelled" {
                                r.cancel_result = Some(value.clone());
                            }
                        }
                        Err(_) => r.state = "confirmed".into(),
                    }
                    r.cleanup = None;
                    result
                });
                let pending: Pending = async move {
                    task.await
                        .unwrap_or_else(|e| Err(CloudError::plain(e.to_string())))
                }
                .boxed()
                .shared();
                r.cleanup = Some(pending.clone());
                pending
            }
        };
        pending.await
    }
}
