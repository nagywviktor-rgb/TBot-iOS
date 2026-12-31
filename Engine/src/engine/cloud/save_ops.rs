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
    pub at: i64,
    promise: Option<Pending>,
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
                !matches!(r.state.as_str(), "duplicate" | "rejected" | "confirmed")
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
                        "preparing" | "submitting" | "uncertain" | "checking"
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
                    at: now,
                    ..Default::default()
                }));
                records.push((key, record.clone()));
                record
            };
            let mut receipt = record.lock();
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
}
