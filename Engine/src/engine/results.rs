use super::native_shared::{
    matching,
    resources::identity::{self, Origin},
};
use super::Shared;
use axum::{
    body::{Body, Bytes},
    extract::DefaultBodyLimit,
    response::{IntoResponse, Response},
    routing::post,
    Router,
};
use http::StatusCode;
use serde_json::{json, Value};
use std::collections::HashSet;
pub mod held;
pub const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_INPUTS: usize = 100_000;
const MAX_ORIGINS: usize = 200_000;
#[derive(Debug)]
pub struct ProjectionError {
    pub status: StatusCode,
    pub message: &'static str,
}
fn invalid(message: &'static str) -> ProjectionError {
    ProjectionError {
        status: StatusCode::BAD_REQUEST,
        message,
    }
}
fn too_large() -> ProjectionError {
    ProjectionError {
        status: StatusCode::PAYLOAD_TOO_LARGE,
        message: "Result projection exceeds the supported size limit.",
    }
}
struct ByteCount(usize);
impl std::io::Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn serialized_size(value: &Value) -> Result<usize, ProjectionError> {
    let mut count = ByteCount(0);
    serde_json::to_writer(&mut count, value)
        .map(|_| count.0)
        .map_err(|_| invalid("Invalid result JSON."))
}
fn envelope<'a>(
    body: &'a Value,
    allowed: &[&str],
    not_object: &'static str,
    unknown_field: &'static str,
) -> Result<(&'a [Value], &'a [Value]), ProjectionError> {
    let object = body.as_object().ok_or_else(|| invalid(not_object))?;
    if object.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid(unknown_field));
    }
    let rows = body["items"]
        .as_array()
        .ok_or_else(|| invalid("items must be an array."))?;
    let ids = body["inputIds"]
        .as_array()
        .ok_or_else(|| invalid("inputIds must be an array."))?;
    if rows.len() != ids.len() {
        return Err(invalid("inputIds must match items."));
    }
    if rows.len() > MAX_INPUTS {
        return Err(too_large());
    }
    Ok((rows.as_slice(), ids.as_slice()))
}
fn bounded_input_id(id: &Value) -> Result<&str, ProjectionError> {
    id.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
        .ok_or_else(|| invalid("Each inputId must be a bounded opaque string."))
}
pub fn project(body: &Value, prepare: bool) -> Result<Value, ProjectionError> {
    let (rows, raw_ids) = envelope(
        body,
        &["items", "inputIds", "filter"],
        "Expected a projection object.",
        "Unknown projection request field.",
    )?;
    if body.get("filter").is_some_and(|v| !v.is_object()) {
        return Err(invalid("filter must be an object."));
    }
    let mut ids = Vec::new();
    let mut unique = HashSet::new();
    let mut universe = Vec::new();
    let mut budget = 0usize;
    for (row, id) in rows.iter().zip(raw_ids) {
        if !row.is_object() {
            return Err(invalid("Each item must be an object."));
        }
        let id = bounded_input_id(id)?;
        if !unique.insert(id.to_owned()) {
            return Err(invalid("inputIds must be unique per input occurrence."));
        }
        ids.push(id.to_owned());
        universe.push(Origin {
            input_id: id.to_owned(),
            alternative_index: None,
        });
        let row_size = serialized_size(row)?;
        budget = budget.checked_add(row_size).ok_or_else(too_large)?;
        if let Some(alts) = row.get("_altMagnets").filter(|v| !v.is_null()) {
            let alts = alts
                .as_array()
                .ok_or_else(|| invalid("_altMagnets must be an array."))?;
            for (index, alt) in alts.iter().enumerate() {
                if alt
                    .get("_altMagnets")
                    .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
                {
                    return Err(invalid("Nested alternatives are not supported."));
                }
                universe.push(Origin {
                    input_id: id.to_owned(),
                    alternative_index: Some(index),
                });
                if universe.len() > MAX_ORIGINS {
                    return Err(too_large());
                }

                budget = budget
                    .checked_add(row_size)
                    .and_then(|n| n.checked_add(serialized_size(alt).ok()?))
                    .ok_or_else(too_large)?;
            }
        }
        if budget > MAX_BYTES || universe.len() > MAX_ORIGINS {
            return Err(too_large());
        }
    }
    let mut projections = if prepare {
        matching::prepare_traced(
            &body["items"],
            body.get("filter").unwrap_or(&json!({})),
            &ids,
        )
    } else {
        identity::merge_traced(rows, &ids)
    }
    .map_err(|_| invalid("The result projection could not be evaluated."))?;
    let mut retained = HashSet::new();
    let mut retained_ids = HashSet::new();
    for projection in &mut projections {
        super::native_shared::canonicalize_json_numbers(&mut projection.item);
        for origin in &projection.origins {
            retained.insert((origin.input_id.clone(), origin.alternative_index));
            retained_ids.insert(origin.input_id.clone());
        }
    }
    let dropped = universe
        .iter()
        .filter(|o| !retained.contains(&(o.input_id.clone(), o.alternative_index)))
        .map(Origin::to_json)
        .collect::<Vec<_>>();
    let wholly_dropped = ids
        .iter()
        .filter(|id| !retained_ids.contains(*id))
        .collect::<Vec<_>>();
    let mut output = Vec::with_capacity(projections.len());
    for projection in projections {
        let identity = row_identity(&projection.item)?;
        let mut value = projection.into_json();
        value["identity"] = identity;
        output.push(value);
    }
    let mut answer = json!({"authority":"rust-v1","projections":null,"droppedOrigins":dropped,"droppedInputIds":wholly_dropped});
    answer["projections"] = Value::Array(output);
    Ok(answer)
}
pub fn row_identity(row: &Value) -> Result<Value, ProjectionError> {
    let object = row
        .as_object()
        .ok_or_else(|| invalid("Identity items must be objects."))?;
    let mut input = serde_json::Map::new();
    for field in ["magnet_link", "magnetLink", "alist_path", "info_hash"] {
        if let Some(value) = object.get(field) {
            input.insert(field.into(), value.clone());
        }
    }
    let input = Value::Object(input);
    let key = identity::key(&input);
    let keys = identity::dispatch("release-identity.keysOf", std::slice::from_ref(&input))
        .ok_or_else(|| invalid("Native identity is unavailable."))?
        .map_err(|_| invalid("Identity could not be evaluated."))?;
    let btih = keys
        .as_array()
        .and_then(|keys| {
            keys.iter()
                .filter_map(Value::as_str)
                .find_map(|key| key.strip_prefix("btih:"))
        })
        .map(str::to_owned);
    Ok(json!({"authority":"rust-identity-v1","key":key,"keys":keys,"btih":btih,"input":input}))
}
pub fn identity_batch(body: &Value) -> Result<Value, ProjectionError> {
    let (rows, ids) = envelope(
        body,
        &["items", "inputIds"],
        "Expected an identity request object.",
        "Unknown identity request field.",
    )?;
    let mut seen = HashSet::new();
    let mut identities = Vec::with_capacity(rows.len());
    for (row, id) in rows.iter().zip(ids) {
        let id = bounded_input_id(id)?;
        if !seen.insert(id) {
            return Err(invalid("inputIds must be unique per input occurrence."));
        }
        let mut receipt = row_identity(row)?;
        receipt["inputId"] = json!(id);
        identities.push(receipt);
    }
    Ok(json!({"authority":"rust-identity-v1","identities":identities}))
}
#[derive(Clone, Copy)]
enum Operation {
    Reconcile,
    Identity,
}
fn error(error: ProjectionError) -> Response {
    (error.status, axum::Json(json!({"error":error.message}))).into_response()
}
fn enqueue<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> tokio::sync::oneshot::Receiver<T> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        if !tx.is_closed() {
            let _ = tx.send(work());
        }
    });
    rx
}
async fn handle(bytes: Bytes, operation: Operation) -> Response {
    if bytes.len() > MAX_BYTES {
        return error(too_large());
    }

    let rx = enqueue(move || {
        serde_json::from_slice::<Value>(&bytes)
            .map_err(|_| invalid("Invalid projection JSON."))
            .and_then(|body| match operation {
                Operation::Reconcile => project(&body, false),
                Operation::Identity => identity_batch(&body),
            })
    });
    match rx.await {
        Ok(Ok(value)) => {
            let bytes = match serde_json::to_vec(&value) {
                Ok(bytes) => bytes,
                Err(_) => return error(invalid("Invalid projection response.")),
            };
            if bytes.len() > MAX_BYTES {
                return error(too_large());
            }
            Response::builder()
                .status(StatusCode::OK)
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(bytes))
                .unwrap()
        }
        Ok(Err(e)) => error(e),
        Err(_) => error(invalid("Result projection worker stopped.")),
    }
}
async fn prepare(
    axum::extract::State(engine): axum::extract::State<Shared>,
    bytes: Bytes,
) -> Response {
    if bytes.len() > MAX_BYTES {
        return error(too_large());
    }
    let body = match serde_json::from_slice::<Value>(&bytes) {
        Ok(v) => v,
        Err(_) => return error(invalid("Invalid projection JSON.")),
    };
    prepare_body(&engine, body).await
}
async fn prepare_held(
    axum::extract::State(engine): axum::extract::State<Shared>,
    bytes: Bytes,
) -> Response {
    if bytes.len() > MAX_BYTES {
        return error(too_large());
    }
    let request = match serde_json::from_slice::<Value>(&bytes) {
        Ok(v) => v,
        Err(_) => return error(invalid("Invalid projection JSON.")),
    };
    let Some(object) = request.as_object() else {
        return error(invalid("Expected a projection object."));
    };
    if object
        .keys()
        .any(|k| !["held", "rows", "idPrefix", "filter"].contains(&k.as_str()))
    {
        return error(invalid("Unknown projection request field."));
    }
    let (Some(token), Some(_)) = (request["held"].as_str(), request["idPrefix"].as_str()) else {
        return error(invalid("held and idPrefix must be strings."));
    };
    let Some(rows) = held::take(token) else {
        return error(ProjectionError {
            status: StatusCode::GONE,
            message: "These rows are no longer held.",
        });
    };
    let built = enqueue(move || {
        held::body(
            rows,
            &request["rows"],
            request["idPrefix"].as_str().unwrap_or(""),
            request.get("filter"),
        )
    })
    .await;
    match built {
        Ok(Ok(body)) => prepare_body(&engine, body).await,
        Ok(Err(e)) => error(e),
        Err(_) => error(invalid("Result projection worker stopped.")),
    }
}
async fn prepare_body(_engine: &Shared, mut body: Value) -> Response {
    if let Some(filter) = body.get_mut("filter").and_then(Value::as_object_mut) {
        filter.insert("lessCertain".into(), json!(true));
        if let Some(raw) = filter.get("query").and_then(Value::as_str) {
            let parsed = super::search::library::search::parse_query_operators(raw, "All");
            if parsed.title_with_year != raw {
                filter.insert("query".into(), json!(parsed.title_with_year));
            }
        }
    }
    match enqueue(move || project(&body, true)).await {
        Ok(Ok(v)) => JsonResponse::respond(v),
        Ok(Err(e)) => error(e),
        Err(_) => error(invalid("Result projection worker stopped.")),
    }
}
struct JsonResponse;
impl JsonResponse {
    fn respond(v: Value) -> Response {
        match serde_json::to_vec(&v) {
            Ok(bytes) if bytes.len() <= MAX_BYTES => Response::builder()
                .status(StatusCode::OK)
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(bytes))
                .unwrap(),
            _ => error(too_large()),
        }
    }
}
async fn reconcile(bytes: Bytes) -> Response {
    handle(bytes, Operation::Reconcile).await
}
async fn identify(bytes: Bytes) -> Response {
    handle(bytes, Operation::Identity).await
}
pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/results/prepare", post(prepare))
        .route("/api/results/prepare-held", post(prepare_held))
        .route("/api/results/reconcile", post(reconcile))
        .route("/api/results/identity", post(identify))
        .layer(DefaultBodyLimit::max(MAX_BYTES))
}
