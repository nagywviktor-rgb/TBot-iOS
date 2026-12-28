use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{Map, Value};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const KEEP: usize = 2;
const TTL: Duration = Duration::from_secs(60);
pub(super) const WINDOW_ONLY: [&str; 9] = [
    "_saved115",
    "_saveState",
    "_saveMessage",
    "_resolving",
    "_resolveError",
    "_resolveAttempted",
    "_prefetchAttempted",
    "_cloudEpoch",
    "_cloudRowKey",
];

struct Entry {
    token: String,
    rows: Vec<Value>,
    at: Instant,
}
static HELD: Lazy<Mutex<VecDeque<Entry>>> = Lazy::new(|| Mutex::new(VecDeque::new()));

pub fn keep(rows: Vec<Value>) -> String {
    let token = format!("held-{}", hex::encode(rand::random::<[u8; 16]>()));
    let old = {
        let mut held = HELD.lock();
        let mut old: Vec<Entry> = Vec::new();
        while held.front().is_some_and(|e| e.at.elapsed() >= TTL) || held.len() >= KEEP {
            old.extend(held.pop_front());
        }
        held.push_back(Entry {
            token: token.clone(),
            rows,
            at: Instant::now(),
        });
        old
    };
    drop(old);
    token
}

pub(super) fn take(token: &str) -> Option<Vec<Value>> {
    let entry = {
        let mut held = HELD.lock();
        let index = held.iter().position(|e| e.token == token)?;
        held.remove(index)?
    };
    (entry.at.elapsed() < TTL).then_some(entry.rows)
}

pub(super) fn as_window_sent(value: &mut Value) {
    match value {
        Value::Number(_) => crate::engine::native_shared::canonicalize_json_numbers(value),
        Value::Array(items) => items.iter_mut().for_each(as_window_sent),
        Value::Object(map) => {
            map.retain(|key, _| !WINDOW_ONLY.contains(&key.as_str()));
            map.values_mut().for_each(as_window_sent);
            if map.keys().any(|key| array_index(key).is_some()) {
                let (mut indexed, named): (Vec<_>, Vec<_>) = std::mem::take(map)
                    .into_iter()
                    .partition(|(key, _)| array_index(key).is_some());
                indexed.sort_by_key(|(key, _)| array_index(key));
                map.extend(indexed);
                map.extend(named);
            }
        }
        _ => {}
    }
}

fn array_index(key: &str) -> Option<u32> {
    let n: u32 = key.parse().ok()?;
    (n != u32::MAX && n.to_string() == key).then_some(n)
}

fn row_budget(row: &Value) -> Result<(usize, usize), super::ProjectionError> {
    if !row.is_object() {
        return Err(super::invalid("Each item must be an object."));
    }
    let row_size = super::serialized_size(row)?;
    let mut bytes = row_size;
    let mut origins = 1usize;
    if let Some(alts) = row.get("_altMagnets").filter(|v| !v.is_null()) {
        let alts = alts
            .as_array()
            .ok_or_else(|| super::invalid("_altMagnets must be an array."))?;
        for alt in alts {
            if alt
                .get("_altMagnets")
                .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
            {
                return Err(super::invalid("Nested alternatives are not supported."));
            }
            origins = origins.checked_add(1).ok_or_else(super::too_large)?;
            bytes = bytes
                .checked_add(row_size)
                .and_then(|n| n.checked_add(super::serialized_size(alt).ok()?))
                .ok_or_else(super::too_large)?;
            if bytes > super::MAX_BYTES || origins > super::MAX_ORIGINS {
                return Err(super::too_large());
            }
        }
    }
    Ok((bytes, origins))
}

pub(super) fn body(
    held: Vec<Value>,
    rows: &Value,
    prefix: &str,
    filter: Option<&Value>,
) -> Result<Value, super::ProjectionError> {
    let items: Vec<Value> = match rows {
        Value::Null => {
            if held.len() > super::MAX_INPUTS {
                return Err(super::too_large());
            }
            let mut budget = 0usize;
            let mut origins = 0usize;
            let mut items = Vec::with_capacity(held.len());
            for mut row in held {
                as_window_sent(&mut row);
                let (row_bytes, row_origins) = row_budget(&row)?;
                budget = budget.checked_add(row_bytes).ok_or_else(super::too_large)?;
                origins = origins
                    .checked_add(row_origins)
                    .ok_or_else(super::too_large)?;
                if budget > super::MAX_BYTES || origins > super::MAX_ORIGINS {
                    return Err(super::too_large());
                }
                items.push(row);
            }
            items
        }
        Value::Array(list) => {
            if list.len() > super::MAX_INPUTS {
                return Err(super::too_large());
            }
            let mut slots: Vec<Option<Value>> = held.into_iter().map(Some).collect();
            let mut placed: Vec<Option<(usize, usize, usize)>> = vec![None; slots.len()];
            let mut items: Vec<Value> = Vec::with_capacity(list.len());
            let mut budget = 0usize;
            let mut origins = 0usize;
            for entry in list {
                let row = match entry {
                    Value::Object(_) => {
                        let (row_bytes, row_origins) = row_budget(entry)?;
                        budget = budget.checked_add(row_bytes).ok_or_else(super::too_large)?;
                        origins = origins
                            .checked_add(row_origins)
                            .ok_or_else(super::too_large)?;
                        if budget > super::MAX_BYTES || origins > super::MAX_ORIGINS {
                            return Err(super::too_large());
                        }
                        entry.clone()
                    }
                    Value::Number(n) => {
                        let index = n
                            .as_u64()
                            .and_then(|i| usize::try_from(i).ok())
                            .filter(|i| *i < slots.len())
                            .ok_or_else(|| super::invalid("Unknown held row."))?;
                        match slots[index].take() {
                            Some(mut row) => {
                                as_window_sent(&mut row);
                                let (row_bytes, row_origins) = row_budget(&row)?;
                                budget =
                                    budget.checked_add(row_bytes).ok_or_else(super::too_large)?;
                                origins = origins
                                    .checked_add(row_origins)
                                    .ok_or_else(super::too_large)?;
                                if budget > super::MAX_BYTES || origins > super::MAX_ORIGINS {
                                    return Err(super::too_large());
                                }
                                placed[index] = Some((items.len(), row_bytes, row_origins));
                                row
                            }
                            None => {
                                let (at, row_bytes, row_origins) = placed[index]
                                    .ok_or_else(|| super::invalid("Unknown held row."))?;
                                budget =
                                    budget.checked_add(row_bytes).ok_or_else(super::too_large)?;
                                origins = origins
                                    .checked_add(row_origins)
                                    .ok_or_else(super::too_large)?;
                                if budget > super::MAX_BYTES || origins > super::MAX_ORIGINS {
                                    return Err(super::too_large());
                                }
                                items[at].clone()
                            }
                        }
                    }
                    _ => return Err(super::invalid("Each row must be a held position or a row.")),
                };
                items.push(row);
            }
            items
        }
        _ => return Err(super::invalid("rows must be null or an array.")),
    };
    let ids: Vec<Value> = (0..items.len())
        .map(|i| Value::String(format!("{prefix}:{i}")))
        .collect();
    let mut body = Map::new();
    body.insert("items".into(), Value::Array(items));
    body.insert("inputIds".into(), Value::Array(ids));
    if let Some(filter) = filter.filter(|f| !f.is_null()) {
        body.insert("filter".into(), filter.clone());
    }
    Ok(Value::Object(body))
}
