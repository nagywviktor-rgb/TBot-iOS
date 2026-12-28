use super::super::{json_error, Shared};
use super::settings;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use http::StatusCode;
use serde_json::{json, Value};

pub fn routes() -> Router<Shared> {
    Router::new().route("/api/proxy-settings", get(get_settings).post(post_settings))
}

fn public(mut settings: Value) -> Value {
    let has_password = settings
        .get("pass")
        .and_then(Value::as_str)
        .is_some_and(|p| !p.is_empty());
    if let Some(object) = settings.as_object_mut() {
        object.remove("pass");
        object.insert("hasPassword".into(), json!(has_password));
    }
    settings
}

async fn get_settings(State(engine): State<Shared>) -> Response {
    let net = &engine.net;
    if net.ready().await.is_err() {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, super::SETUP_FAILED);
    }
    if net.is_server() {
        let Ok(mut routes) = net.source_routes().await else {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Source list unavailable.",
            );
        };
        for (_, route) in routes.as_object_mut().into_iter().flatten() {
            if route["mode"] != "local" {
                *route = json!({"mode":"direct","primary":"direct","label":"Direct","description":"Connects directly from Osaka."});
            }
        }
        return Json(json!({"settings":{"enabled":false,"serverDirect":true},"sourceRoutes":routes,"network":{}})).into_response();
    }
    match net.source_routes().await {
        Ok(routes) => Json(json!({ "settings": public(net.proxy_settings()), "sourceRoutes": routes, "network": net.network_snapshot() })).into_response(),
        Err(message) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &message),
    }
}

async fn post_settings(State(engine): State<Shared>, body: Option<Json<Value>>) -> Response {
    if engine.net.is_server() {
        return json_error(StatusCode::FORBIDDEN, "The server connects directly.");
    }

    match tokio::spawn(post_settings_control(engine, body)).await {
        Ok(response) => response,
        Err(_) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Proxy settings could not be updated.",
        ),
    }
}

async fn post_settings_control(engine: Shared, body: Option<Json<Value>>) -> Response {
    let net = &engine.net;
    if net.ready().await.is_err() {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, super::SETUP_FAILED);
    }
    let body = body.map(|Json(v)| v).unwrap_or(Value::Null);

    if body.get("settings").is_none() && body.get("autoProxy").and_then(Value::as_bool).is_none() {
        return json_error(StatusCode::BAD_REQUEST, "Send settings or autoProxy.");
    }
    let result: Result<Value, String> = async {
        let requested = settings::normalize(body.get("settings").unwrap_or(&Value::Null));

        let source_routes = net.source_routes().await?;
        let before = net.current_settings();
        let applied = match body.get("autoProxy").and_then(Value::as_bool) {
            Some(enabled) => net.set_auto_proxy(enabled).await?,
            None => net.apply(&requested.to_json()).await?,
        };
        let s = settings::normalize(&applied["settings"]);
        if s.enabled != before.enabled
            || s.kind != before.kind
            || s.host != before.host
            || s.port != before.port
            || s.bypass_tun != before.bypass_tun
            || s.direct_interface != before.direct_interface
            || s.bypass_tun
        {

            let _ = engine.net.inner.changes.send(());
        }
        let reachable = if s.enabled { json!(net.probe_reachable().await) } else { Value::Null };
        Ok(json!({ "settings": public(s.to_json()), "reachable": reachable, "sourceRoutes": source_routes, "network": net.network_snapshot() }))
    }
    .await;
    match result {
        Ok(value) => Json(value).into_response(),
        Err(message) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &message),
    }
}
