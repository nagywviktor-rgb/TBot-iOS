use std::{cell::RefCell, collections::HashMap};

thread_local! {
 static STRINGS:RefCell<HashMap<&'static str,HashMap<String,Vec<String>>>>=RefCell::new(HashMap::new());
 static TEXT:RefCell<HashMap<&'static str,HashMap<String,String>>>=RefCell::new(HashMap::new());
}
const LIMIT: usize = 20_000;
fn store<V>(c: &mut HashMap<&'static str, HashMap<String, V>>, tag: &'static str, key: &str, v: V) {
    if c.values().map(HashMap::len).sum::<usize>() >= LIMIT {
        c.clear()
    }
    c.entry(tag).or_default().insert(key.to_owned(), v);
}
pub fn strings(tag: &'static str, key: &str, compute: impl FnOnce() -> Vec<String>) -> Vec<String> {
    if let Some(v) = STRINGS.with(|c| c.borrow().get(tag).and_then(|m| m.get(key)).cloned()) {
        return v;
    }
    let v = compute();
    STRINGS.with(|c| store(&mut c.borrow_mut(), tag, key, v.clone()));
    v
}
pub fn text(tag: &'static str, key: &str, compute: impl FnOnce() -> String) -> String {
    if let Some(v) = TEXT.with(|c| c.borrow().get(tag).and_then(|m| m.get(key)).cloned()) {
        return v;
    }
    let v = compute();
    TEXT.with(|c| store(&mut c.borrow_mut(), tag, key, v.clone()));
    v
}
