use anyhow::Context;
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use saga_core::Config;
use serde_json::json;
use std::{path::PathBuf, sync::Arc};

#[derive(Clone)]
struct AppState {
    config: Arc<Config>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let path = config_path();
    let config = Config::load(&path).with_context(|| format!("loading {}", path.display()))?;
    let listen = config.server.listen.clone();
    let app = app(AppState { config: Arc::new(config) });

    let listener = tokio::net::TcpListener::bind(&listen).await.with_context(|| format!("binding {listen}"))?;
    tracing::info!("saga-router listening on {listen}");
    axum::serve(listener, app).await?;
    Ok(())
}

/// `--config <path>`, else `$SAGA_ROUTER_CONFIG`, else `~/.saga-router/config.toml`.
fn config_path() -> PathBuf {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--config" {
            if let Some(p) = args.next() {
                return p.into();
            }
        }
    }
    if let Ok(p) = std::env::var("SAGA_ROUTER_CONFIG") {
        return p.into();
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".saga-router").join("config.toml")
}

fn app(state: AppState) -> Router {
    let v1 = Router::new()
        .route("/models", get(list_models))
        .route("/chat/completions", post(chat_completions))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_api_key));
    Router::new().route("/health", get(|| async { "ok" })).nest("/v1", v1).with_state(state)
}

async fn require_api_key(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let presented = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    match presented {
        Some(k) if state.config.api_keys.iter().any(|allowed| allowed == k) => next.run(req).await,
        _ => openai_error(StatusCode::UNAUTHORIZED, "invalid or missing API key"),
    }
}

async fn list_models(State(state): State<AppState>) -> Json<serde_json::Value> {
    let mut data: Vec<_> = state
        .config
        .providers
        .iter()
        .flat_map(|p| p.models.iter().map(move |m| format!("{}/{}", p.id, m)))
        .chain(state.config.combos.iter().map(|c| c.name.clone()))
        .map(|id| json!({ "id": id, "object": "model", "owned_by": "saga-router" }))
        .collect();
    data.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    Json(json!({ "object": "list", "data": data }))
}

async fn chat_completions() -> Response {
    // Fase 1: passthrough + combo/account fallback lands here.
    openai_error(StatusCode::NOT_IMPLEMENTED, "chat completions not implemented yet")
}

fn openai_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": { "message": message, "type": "saga_router_error" } }))).into_response()
}
