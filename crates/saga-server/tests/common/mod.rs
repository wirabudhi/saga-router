//! Shared test rig: a scripted upstream and a real Saga Router on ephemeral ports.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use serde_json::{json, Value};

use saga_config::Config;
use saga_store::Store;

#[derive(Clone, Debug)]
pub struct Seen {
    pub path: String,
    pub token: String,
    pub headers: HeaderMap,
    pub body: Value,
}

pub type Log = Arc<Mutex<Vec<Seen>>>;

/// Behaviour is chosen by the bearer token the router sends.
async fn upstream(State(log): State<Log>, uri: axum::http::Uri, headers: HeaderMap, body: Bytes) -> Response {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("")
        .to_string();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    log.lock().unwrap().push(Seen { path: uri.path().to_string(), token: token.clone(), headers, body: body.clone() });
    let model = body["model"].as_str().unwrap_or("").to_string();
    let stream = body["stream"].as_bool().unwrap_or(false);
    match token.as_str() {
        "expired" => (StatusCode::UNAUTHORIZED, axum::Json(json!({"code": 11002, "msg": "token expired"}))).into_response(),
        "rl" => (StatusCode::TOO_MANY_REQUESTS, axum::Json(json!({"error": {"message": "Rate limit reached"}}))).into_response(),
        "bad" => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": {"message": "context_length_exceeded"}}))).into_response(),
        "dead" => (StatusCode::UNAUTHORIZED, axum::Json(json!({"error": {"message": "invalid api key"}}))).into_response(),
        "boom" => (StatusCode::INTERNAL_SERVER_ERROR, "upstream exploded").into_response(),
        "cb6004" => (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"code": 6004, "msg": "超出频率限制，将于 2099-01-01 00:00:00 UTC+8 重置"})),
        )
            .into_response(),
        "cn-nofinish" => sse(vec![
            json!({"id": "c", "object": "chat.completion.chunk", "model": model, "choices": [{"index": 0, "delta": {"role": "assistant", "content": "ni hao"}, "finish_reason": ""}]}),
        ]),
        "empty" if stream => sse(vec![
            json!({"id": "e", "object": "chat.completion.chunk", "model": model, "choices": [{"index": 0, "delta": {"role": "assistant", "reasoning_content": "hmm"}}]}),
            json!({"id": "e", "object": "chat.completion.chunk", "model": model, "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
        ]),
        "empty" => axum::Json(json!({
            "id": "e", "object": "chat.completion", "model": model,
            "choices": [{"index": 0, "message": {"role": "assistant", "content": ""}, "finish_reason": null}]
        }))
        .into_response(),
        _ if stream => sse(vec![
            json!({"id": "s1", "object": "chat.completion.chunk", "model": model, "choices": [{"index": 0, "delta": {"role": "assistant", "content": "Hel"}}]}),
            json!({"id": "s1", "object": "chat.completion.chunk", "model": model, "choices": [{"index": 0, "delta": {"content": "lo"}, "finish_reason": "stop"}]}),
            json!({"id": "s1", "object": "chat.completion.chunk", "model": model, "choices": [], "usage": {"prompt_tokens": 11, "completion_tokens": 2}}),
        ]),
        _ => axum::Json(json!({
            "id": "j1", "object": "chat.completion", "model": model,
            "choices": [{"index": 0, "message": {"role": "assistant", "content": format!("hi from {token}")}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 5, "completion_tokens": 3}
        }))
        .into_response(),
    }
}

/// Scripted CodeBuddy refresh endpoint, keyed by `X-Refresh-Token`.
async fn refresh(State(log): State<Log>, uri: axum::http::Uri, headers: HeaderMap) -> Response {
    let rt = headers.get("x-refresh-token").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    log.lock().unwrap().push(Seen { path: uri.path().to_string(), token: rt.clone(), headers, body: Value::Null });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let data = match rt.as_str() {
        "r-good" => json!({"accessToken": "ok-renewed", "refreshToken": "r-good-2", "expiresIn": 3600}),
        "r-short" => json!({"accessToken": "ok-short", "refreshToken": "r-rotated", "expiresIn": 1}),
        "r-rotated" => json!({"accessToken": "ok-rotated", "expiresIn": 3600}),
        _ => return axum::Json(json!({"code": 11001, "msg": "invalid refresh token"})).into_response(),
    };
    axum::Json(json!({"code": 0, "msg": "OK", "data": data})).into_response()
}

/// CodeBuddy billing: `ok-*` tokens get one monthly pack, `expired` gets 401.
async fn billing(State(log): State<Log>, uri: axum::http::Uri, headers: HeaderMap) -> Response {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim_start_matches("Bearer ")
        .to_string();
    log.lock().unwrap().push(Seen { path: uri.path().to_string(), token: token.clone(), headers, body: Value::Null });
    if !token.starts_with("ok") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    axum::Json(json!({"code": 0, "data": {"Response": {"Data": {"Accounts": [{
        "CycleCapacitySizePrecise": "500", "CycleCapacityUsedPrecise": "120.5",
        "CycleStartTime": "2026-12-01 00:00:00", "CycleEndTime": "2099-12-31 23:59:59",
        "DeductionEndTime": 4133980800000_i64
    }]}}}}))
    .into_response()
}

fn sse(events: Vec<Value>) -> Response {
    let mut text = String::new();
    for e in events {
        text.push_str(&format!("data: {e}\n\n"));
    }
    text.push_str("data: [DONE]\n\n");
    Response::builder()
        .header("content-type", "text/event-stream")
        .body(Body::from(text))
        .unwrap()
}

/// Start the scripted upstream; returns its base URL (`http://…/v1`) and request log.
pub async fn start_upstream() -> (String, Log) {
    let log: Log = Arc::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(upstream))
        .route("/v2/chat/completions", post(upstream))
        .route("/v2/plugin/auth/token/refresh", post(refresh))
        .route("/v2/billing/meter/get-user-resource", post(billing))
        .with_state(log.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), log)
}

pub struct Rig {
    pub url: String,
    pub key: String,
    pub store: Arc<Store>,
    pub state: saga_server::Shared,
    pub client: reqwest::Client,
}

/// Start Saga Router with this config (`{UP}` is replaced by the upstream origin).
pub async fn start_router(config_toml: &str, upstream_origin: &str) -> Rig {
    start_router_with_store(config_toml, upstream_origin, Arc::new(Store::open_in_memory().unwrap())).await
}

/// Same, reusing a store (to test what survives a restart).
pub async fn start_router_with_store(config_toml: &str, upstream_origin: &str, store: Arc<Store>) -> Rig {
    let cfg = Config::parse(&config_toml.replace("{UP}", upstream_origin)).expect("test config");
    let (_, key) = store.create_key("test", 1).unwrap();
    let state = saga_server::AppState::new(cfg, store.clone()).unwrap();
    let app = saga_server::router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Rig { url: format!("http://{addr}"), key, store, state, client: reqwest::Client::new() }
}

impl Rig {
    pub async fn chat(&self, body: Value) -> reqwest::Response {
        self.client
            .post(format!("{}/v1/chat/completions", self.url))
            .bearer_auth(&self.key)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    /// Give fire-and-forget store writes a moment to land.
    pub async fn settle(&self) {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
}
