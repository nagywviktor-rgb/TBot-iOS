use serde_json::Value;
use tokio::sync::oneshot;

pub async fn call(path: &str, args: Value) -> Result<Value, String> {
    let path = path.to_owned();
    blocking(move || call_blocking(&path, args)).await
}

pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (reply, receive) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        if !reply.is_closed() {
            let _ = reply.send(work());
        }
    });
    receive
        .await
        .map_err(|_| "The native helper request could not complete.".to_string())?
}

pub fn call_blocking(path: &str, args: Value) -> Result<Value, String> {
    let args = match args {
        Value::Array(values) => values,
        other => vec![other],
    };
    let started = std::time::Instant::now();
    let result = super::native_shared::dispatch(path, &args)
        .ok_or_else(|| format!("Unknown native shared helper: {path}"))?;
    let took = started.elapsed().as_millis();
    if took >= 250 {
        crate::log::log(format!("[SharedRust] {path} took {took} ms"));
    }
    result
}
