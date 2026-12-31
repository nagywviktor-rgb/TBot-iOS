use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};

#[derive(Clone, Copy)]
pub(super) enum Verdict {
    Keep,
    LessCertain(&'static str),
    Drop,
}

const BUDGET: usize = 32 * 1024 * 1024;

#[derive(Default)]
struct Answers {
    verdicts: HashMap<Vec<u8>, Verdict>,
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
        let answers = self.by_options.get_mut(options)?;
        answers.used = self.clock;
        Some(answers)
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

// Cache the complete verdict for a specific query and its projected evidence.
// Changed aliases, title, season count or merged row fields always get new keys.
pub(super) fn cached(
    options: Option<&[u8]>,
    item: &Value,
    decide: impl FnOnce() -> Result<Verdict, String>,
) -> Result<Verdict, String> {
    let (Some(options), Some(fields)) = (options, item.as_object()) else {
        return decide();
    };
    // The positions are fixed. A missing field encodes as null and a present
    // null as [null], so the key retains the exact projected evidence.
    let projected = super::filter::JUDGED.map(|k| fields.get(k).map(|v| [v]));
    let Ok(text) = serde_json::to_vec(&projected) else {
        return decide();
    };
    let size = text.capacity() + std::mem::size_of::<(Vec<u8>, Verdict)>();
    if size.saturating_add(options.len()) > BUDGET {
        return decide();
    }
    let known = table()
        .answers(options)
        .and_then(|answers| answers.verdicts.get(&text))
        .copied();
    if let Some(verdict) = known {
        return Ok(verdict);
    }
    // Compute outside the mutex so unrelated batches still run in parallel.
    let verdict = decide()?;
    let mut table = table();
    let answers = table.room(BUDGET, options, size);
    if answers.verdicts.insert(text, verdict).is_none() {
        answers.bytes += size;
        table.bytes += size;
    }
    Ok(verdict)
}

#[test]
fn shared_verdict_tracks_evidence_and_never_caches_failures() {
    use serde_json::json;
    let pick = json!({"query":"Test Series","lessCertain":true,"exactPickMeta":{"seasonCount":2}});
    let key = options(&pick).unwrap();
    let mut item = json!({"title":"Test.Series.S03","id":1});
    let decision = |row: &Value| {
        cached(Some(&key), row, || {
            Ok(Verdict::LessCertain("season_outside_known_range"))
        })
    };
    decision(&item).unwrap();
    item["id"] = json!(2);
    assert!(matches!(
        cached(Some(&key), &item, || panic!(
            "unchanged evidence should reuse the verdict"
        )),
        Ok(Verdict::LessCertain("season_outside_known_range"))
    ));
    for field in super::filter::JUDGED {
        let mut changed = item.clone();
        changed[field] = Value::Null;
        assert!(cached(Some(&key), &changed, || Err("interrupted".into())).is_err());
        assert!(matches!(
            cached(Some(&key), &changed, || Ok(Verdict::Drop)),
            Ok(Verdict::Drop)
        ));
    }
    let mut corrected = pick;
    corrected["exactPickMeta"]["seasonCount"] = json!(3);
    let updated = options(&corrected).unwrap();
    assert!(matches!(
        cached(Some(&updated), &item, || Ok(Verdict::Keep)),
        Ok(Verdict::Keep)
    ));
    assert!(matches!(decision(&item), Ok(Verdict::LessCertain(_))));
}
