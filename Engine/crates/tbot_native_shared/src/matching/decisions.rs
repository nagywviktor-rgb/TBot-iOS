use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};

const BUDGET: usize = 32 * 1024 * 1024;

#[derive(Default)]
struct Answers {
    kept: HashMap<Vec<u8>, bool>,
    rescues: HashMap<Vec<u8>, Option<String>>,
    bytes: usize,
    used: u64,
}

#[derive(Default)]
struct Table {
    by_options: HashMap<Vec<u8>, Answers>,
    bytes: usize,
    clock: u64,
}

impl Table {
    fn answers(&mut self, options: &[u8]) -> Option<&mut Answers> {
        self.clock += 1;
        let now = self.clock;
        self.by_options.get_mut(options).map(|answers| {
            answers.used = now;
            answers
        })
    }

    fn room(&mut self, budget: usize, options: &[u8], size: usize) -> &mut Answers {
        loop {
            let needed = size
                + if self.by_options.contains_key(options) {
                    0
                } else {
                    options.len()
                };
            if self.bytes + needed <= budget {
                break;
            }
            let oldest = self
                .by_options
                .iter()
                .filter(|(key, _)| key.as_slice() != options)
                .min_by_key(|(_, answers)| answers.used)
                .map(|(key, _)| key.clone());
            let Some(key) = oldest.or_else(|| {
                self.by_options
                    .contains_key(options)
                    .then(|| options.to_vec())
            }) else {
                break;
            };
            let forgotten = self.by_options.remove(&key).expect("a listed options text");
            self.bytes -= forgotten.bytes;
        }
        self.clock += 1;
        let now = self.clock;
        if !self.by_options.contains_key(options) {
            self.bytes += options.len();
            self.by_options.insert(
                options.to_vec(),
                Answers {
                    bytes: options.len(),
                    ..Default::default()
                },
            );
        }
        let answers = self.by_options.get_mut(options).expect("just made");
        answers.used = now;
        answers
    }

    fn remember<T>(
        &mut self,
        budget: usize,
        options: &[u8],
        size: usize,
        insert: impl FnOnce(&mut Answers) -> Option<T>,
    ) {
        let answers = self.room(budget, options, size);
        if insert(answers).is_none() {
            answers.bytes += size;
            self.bytes += size;
        }
    }
}

fn table() -> MutexGuard<'static, Table> {
    static TABLE: OnceLock<Mutex<Table>> = OnceLock::new();
    TABLE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) fn options(opts: &Value) -> Option<Vec<u8>> {
    serde_json::to_vec(opts).ok()
}

pub(super) fn keep(
    options: Option<&[u8]>,
    item: &Value,
    decide: impl FnOnce() -> Result<bool, String>,
) -> Result<bool, String> {
    let (Some(options), Ok(text)) = (options, serde_json::to_vec(item)) else {
        return decide();
    };
    let known = table()
        .answers(options)
        .and_then(|answers| answers.kept.get(&text))
        .copied();
    if let Some(keep) = known {
        return Ok(keep);
    }
    let keep = decide()?;
    let size = text.len();
    table().remember(BUDGET, options, size, |answers| {
        answers.kept.insert(text, keep)
    });
    Ok(keep)
}

pub(super) fn rescue(
    options: Option<&[u8]>,
    item: &Value,
    decide: impl FnOnce() -> Result<Option<String>, String>,
) -> Result<Option<String>, String> {
    let (Some(options), Ok(text)) = (options, serde_json::to_vec(item)) else {
        return decide();
    };
    {
        let mut table = table();
        if let Some(answers) = table.answers(options) {
            if answers.kept.get(&text) == Some(&true) {
                return Ok(None);
            }
            if let Some(reason) = answers.rescues.get(&text) {
                return Ok(reason.clone());
            }
        }
    }
    let reason = decide()?;
    let size = text.len() + reason.as_ref().map_or(0, String::len);
    table().remember(BUDGET, options, size, |answers| {
        answers.rescues.insert(text, reason.clone())
    });
    Ok(reason)
}
