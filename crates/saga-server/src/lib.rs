//! Saga Router HTTP server: `/v1/chat/completions`, `/v1/models`, `/health`.

pub mod health;
pub mod import;
pub mod proxy;
pub mod tokens;
pub mod writer;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;

use saga_config::Config;
use saga_core::Upstream;
use saga_store::Store;

pub use health::Health;

/// Largest accepted request body (long agent conversations get big).
pub const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

pub struct AppState {
    pub config: Config,
    pub store: Arc<Store>,
    pub upstream: Upstream,
    pub health: Health,
    pub tokens: tokens::Tokens,
    /// Ordered background writes to `store`.
    pub writer: writer::Writer,
}

pub type Shared = Arc<AppState>;

impl AppState {
    pub fn new(config: Config, store: Arc<Store>) -> Result<Shared, Box<dyn std::error::Error>> {
        let now = saga_core::time::now_ms();
        let health = Health::new(config.providers.len(), store.load_cooldowns(now)?);
        let writer = writer::Writer::new(store.clone());
        Ok(Arc::new(AppState { config, store, upstream: Upstream::new()?, health, tokens: Default::default(), writer }))
    }
}

pub fn router(state: Shared) -> Router {
    Router::new()
        .route("/health", get(|| async { Json(json!({ "status": "ok" })) }))
        .route("/v1/models", get(list_models))
        .route("/v1/chat/completions", post(proxy::chat_completions))
        .route("/chat/completions", post(proxy::chat_completions))
        .fallback(|| async { error_response(StatusCode::NOT_FOUND, "not_found", "no such route") })
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

/// OpenAI-style error response.
pub fn error_response(status: StatusCode, code: &str, message: &str) -> Response {
    let kind = match status.as_u16() {
        401 => "authentication_error",
        429 => "rate_limit_error",
        400..=499 => "invalid_request_error",
        _ => "server_error",
    };
    (status, Json(json!({ "error": { "message": message, "type": kind, "code": code } }))).into_response()
}

/// The client's key from `Authorization: Bearer …` or `x-api-key`.
fn client_key(headers: &HeaderMap) -> Option<String> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")));
    let x_api_key = headers.get("x-api-key").and_then(|v| v.to_str().ok());
    bearer.or(x_api_key).map(str::trim).filter(|k| !k.is_empty()).map(str::to_string)
}

/// Check the client's API key. `Err` is the response to send back.
pub async fn authorize(state: &Shared, headers: &HeaderMap) -> Result<(), Response> {
    if !state.config.server.require_api_key {
        return Ok(());
    }
    let Some(key) = client_key(headers) else {
        return Err(error_response(StatusCode::UNAUTHORIZED, "missing_api_key", "missing API key"));
    };
    let store = state.store.clone();
    let now = saga_core::time::now_ms();
    let found = tokio::task::spawn_blocking(move || store.verify_key(&key, now)).await;
    match found {
        Ok(Ok(Some(_))) => Ok(()),
        Ok(Ok(None)) => Err(error_response(StatusCode::UNAUTHORIZED, "invalid_api_key", "invalid API key")),
        Ok(Err(e)) => {
            tracing::error!(error = %e, "api key lookup failed");
            Err(error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", "key check failed"))
        }
        Err(e) => {
            tracing::error!(error = %e, "api key lookup task failed");
            Err(error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", "key check failed"))
        }
    }
}

async fn list_models(State(state): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(resp) = authorize(&state, &headers).await {
        return resp;
    }
    let data: Vec<_> = state
        .config
        .listed_models()
        .into_iter()
        .map(|(id, owner)| json!({ "id": id, "object": "model", "created": 0, "owned_by": owner }))
        .collect();
    Json(json!({ "object": "list", "data": data })).into_response()
}

/// Bind and serve until Ctrl-C / SIGTERM.
pub async fn serve(state: Shared) -> Result<(), Box<dyn std::error::Error>> {
    let server = &state.config.server;
    let host = server.host.trim_start_matches('[').trim_end_matches(']');
    let addr: SocketAddr = match host.parse::<std::net::IpAddr>() {
        Ok(ip) => SocketAddr::new(ip, server.port),
        Err(_) if host.eq_ignore_ascii_case("localhost") => SocketAddr::from(([127, 0, 0, 1], server.port)),
        Err(_) => return Err(format!("server.host must be an IP address or localhost, got {host:?}").into()),
    };
    if state.config.server.require_api_key && state.store.active_key_count()? == 0 {
        tracing::warn!("no API keys yet; every /v1 request will be refused. Create one: saga-router keys create <name>");
    }
    if state.config.providers.is_empty() {
        tracing::warn!("no providers configured; edit config.toml or run saga-router import-9router");
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, providers = state.config.providers.len(), combos = state.config.combos.len(), "Saga Router listening");
    axum::serve(listener, router(state)).with_graceful_shutdown(shutdown_signal()).await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
    tracing::info!("shutting down");
}
