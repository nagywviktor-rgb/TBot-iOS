use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const KEEP: usize = 2;
const TTL: Duration = Duration::from_secs(60);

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
