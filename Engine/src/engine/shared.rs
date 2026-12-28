use serde_json::Value;
use tokio::sync::oneshot;

pub async fn call(path: &str, args: Value) -> Result<Value, String> {
    let path = path.to_owned();
    let (reply, receive) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        reply_if_listening(reply, || call_blocking(&path, args));
    });
    receive
        .await
        .map_err(|_| "The native helper request could not complete.".to_string())?
}

fn reply_if_listening<F>(reply: oneshot::Sender<Result<Value, String>>, work: F)
where
    F: FnOnce() -> Result<Value, String>,
{
    if reply.is_closed() {
        return;
    }
    let _ = reply.send(work());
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
