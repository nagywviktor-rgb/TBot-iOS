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

    pub async fn submit<F>(&self, owner: &str, id: &str, hash: &str, work: F) -> Outcome
    where
        F: FnOnce(Operation, bool) -> BoxFuture<'static, Outcome> + Send + 'static,
    {
        if !valid_id(id) {
            return Err(CloudError::status("Invalid save operation.", 400));
        }
        let pending = {
            let key = Self::key(owner, id);
            let mut records = self.records.lock();
            let now = (self.now)();
            records.retain(|(_, op)| {
                let r = op.lock();
                r.cleanup.is_some()
                    || !matches!(
                        r.state.as_str(),
                        "duplicate" | "rejected" | "cancelled" | "confirmed"
                    )
                    || now.saturating_sub(r.at) <= 86_400_000
            });
            let same = records
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, r)| r.clone());
            if same.as_ref().is_some_and(|op| op.lock().hash != hash) {
                return Err(fail("That save ID belongs to a different download."));
            }
            // A sheet can close before the server responds. Another sheet may
            // have a new operation ID, but an ambiguous write still owns this
            // hash. Only a fresh read may turn it into a confirmed duplicate.
            let active = records.iter().find_map(|(_, op)| {
                let r = op.lock();
                (r.owner == owner
                    && r.hash == hash
                    && matches!(
                        r.state.as_str(),
                        "preparing" | "submitting" | "uncertain" | "checking" | "cancelling"
                    ))
                .then(|| op.clone())
            });
            let record = if let Some(op) = active.or(same) {
                op
            } else {
                if records.len() >= self.max_records {
                    return Err(fail(
                        "Too many retained save operations. Check pending Cloud downloads first.",
                    ));
                }
                let record = Arc::new(Mutex::new(Receipt {
                    id: id.into(),
                    owner: owner.into(),
                    hash: hash.into(),
                    state: "new".into(),
                    ownership: "unknown".into(),
                    at: now,
                    ..Default::default()
                }));
                records.push((key, record.clone()));
                record
            };
            let mut receipt = record.lock();
            if matches!(receipt.state.as_str(), "cancelled" | "cancelling") {
                return Err(fail(
                    "This save was cancelled. Check Cloud before starting another download.",
                ));
            }
            if matches!(receipt.state.as_str(), "new" | "uncertain" | "rejected") {
                let verify_only = receipt.state == "uncertain";
                receipt.state = if verify_only { "checking" } else { "preparing" }.into();
                receipt.at = now;
                let op = record.clone();
                let task = tokio::spawn(async move {
                    let result = work(op.clone(), verify_only).await;
                    let mut r = op.lock();
                    match r.state.as_str() {
                        "submitting" | "checking" => r.state = "uncertain".into(),
                        "preparing" => r.state = "rejected".into(),
                        _ => {}
                    }
                    result
                });
                receipt.promise = Some(
                    async move {
                        task.await.unwrap_or_else(|_| {
                            Err(fail("Save interrupted. Check Cloud before trying again."))
                        })
                    }
                    .boxed()
                    .shared(),
                );
            }
            receipt
                .promise
                .clone()
                .ok_or_else(|| fail("The save is not available. Check Cloud."))?
        };
        let mut result = pending.await?;
        if let Some(obj) = result.as_object_mut() {
            obj.insert("operationId".into(), json!(id));
        }
        Ok(result)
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
