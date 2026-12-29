use serde_json::Value;
pub mod activity;
pub mod identity;
pub mod kind;
pub fn dispatch(p: &str, a: &[Value]) -> Option<Result<Value, String>> {
    activity::dispatch(p, a)
        .or_else(|| kind::dispatch(p, a))
        .or_else(|| identity::dispatch(p, a))
}
