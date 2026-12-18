//! Saga Router HTTP server: `/v1/chat/completions`, `/v1/models`, `/health`.

#[cfg(feature = "dashboard")]
pub mod dashboard;
pub mod health;
pub mod import;
pub mod proxy;
pub mod tokens;
pub mod writer;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;

use saga_config::{Config, ConfigError};
use saga_core::Upstream;
use saga_store::Store;

pub use health::Health;

/// Largest accepted request body (long agent conversations get big).
pub const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

pub struct AppState {
    /// Live config. Take one snapshot per request with [`AppState::config`].
    config: RwLock<Arc<Config>>,
    /// Where the config came from; `None` in tests (no reload, no saving).
    config_path: Option<PathBuf>,
    pub store: Arc<Store>,
    pub upstream: Upstream,
    pub health: Health,
    pub tokens: tokens::Tokens,
    /// Ordered background writes to `store`.
    pub writer: writer::Writer,
    #[cfg(feature = "dashboard")]
    pub dashboard: dashboard::Dashboard,
}

pub type Shared = Arc<AppState>;

impl AppState {
    pub fn new(config: Config, store: Arc<Store>) -> Result<Shared, Box<dyn std::error::Error>> {
        AppState::with_config_path(config, store, None)
    }

    /// Like [`AppState::new`], remembering the file so the config can be
    /// reloaded (SIGHUP) and saved.
    pub fn with_config_path(
        config: Config,
        store: Arc<Store>,
        config_path: Option<PathBuf>,
    ) -> Result<Shared, Box<dyn std::error::Error>> {
        let now = saga_core::time::now_ms();
        let health = Health::new(store.load_cooldowns(now)?);
        let writer = writer::Writer::new(store.clone());
        Ok(Arc::new(AppState {
            config: RwLock::new(Arc::new(config)),
            config_path,
            store,
            upstream: Upstream::new()?,
            health,
            tokens: Default::default(),
            writer,
            #[cfg(feature = "dashboard")]
            dashboard: Default::default(),
        }))
    }

    /// The config as it is now. Hold on to it for the whole request so
    /// provider indexes stay valid.
    pub fn config(&self) -> Arc<Config> {
        self.config.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn config_path(&self) -> Option<&std::path::Path> {
        self.config_path.as_deref()
    }

    /// Switch to `next`. `[server]` stays as it is: host and port only
    /// change with a restart.
    pub fn set_config(&self, mut next: Config) -> Result<(), ConfigError> {
        let mut live = self.config.write().unwrap_or_else(|p| p.into_inner());
        next.server = live.server.clone();
        next.validate()?;
        *live = Arc::new(next);
        drop(live);
        self.tokens.forget_all();
        Ok(())
    }

    /// Read the config file again and switch to it.
    pub fn reload(&self) -> Result<(), ConfigError> {
        let path = self.config_path.as_deref().ok_or_else(|| ConfigError("no config file to reload".into()))?;
        self.set_config(Config::load(path)?)
    }

    /// The config as written in the file (without SAGA_HOST/SAGA_PORT
    /// overrides), to edit and pass to [`AppState::save_config`].
    pub fn file_config(&self) -> Result<Config, ConfigError> {
        match self.config_path.as_deref() {
            Some(path) => Config::load(path),
            None => Ok((*self.config()).clone()),
        }
    }

    /// Validate, write the file (mode 600, previous copy kept as
    /// `config.toml.bak`) and switch to it.
    pub fn save_config(&self, next: Config) -> Result<(), ConfigError> {
        next.validate()?;
        if let Some(path) = self.config_path.as_deref() {
            write_config_file(path, &next.to_toml()).map_err(|e| ConfigError(format!("cannot write {}: {e}", path.display())))?;
        }
        self.set_config(next)
    }
}

/// Replace `path` atomically with `text`, mode 600; keep the old file as `<name>.bak`.
pub fn write_config_file(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if path.exists() {
        let bak = path.with_extension("toml.bak");
        std::fs::copy(path, &bak)?;
        saga_store::restrict_permissions(&bak);
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    saga_store::restrict_permissions(&tmp);
    std::fs::rename(&tmp, path)
}

pub fn router(state: Shared) -> Router {
    let app = Router::new();
    #[cfg(feature = "dashboard")]
    let app = app.merge(dashboard::routes(state.clone()));
    app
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
    if !state.config().server.require_api_key {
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
        .config()
        .listed_models()
        .into_iter()
        .map(|(id, owner)| json!({ "id": id, "object": "model", "created": 0, "owned_by": owner }))
        .collect();
    Json(json!({ "object": "list", "data": data })).into_response()
}

/// Bind and serve until Ctrl-C / SIGTERM.
pub async fn serve(state: Shared) -> Result<(), Box<dyn std::error::Error>> {
    let cfg = state.config();
    let server = &cfg.server;
    let host = server.host.trim_start_matches('[').trim_end_matches(']');
    let addr: SocketAddr = match host.parse::<std::net::IpAddr>() {
        Ok(ip) => SocketAddr::new(ip, server.port),
        Err(_) if host.eq_ignore_ascii_case("localhost") => SocketAddr::from(([127, 0, 0, 1], server.port)),
        Err(_) => return Err(format!("server.host must be an IP address or localhost, got {host:?}").into()),
    };
    if server.require_api_key && state.store.active_key_count()? == 0 {
        tracing::warn!("no API keys yet; every /v1 request will be refused. Create one: saga-router keys create <name>");
    }
    if cfg.providers.is_empty() {
        tracing::warn!("no providers configured; edit config.toml or run saga-router import-9router");
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, providers = cfg.providers.len(), combos = cfg.combos.len(), "Saga Router listening");
    drop(cfg);
    spawn_reload_on_hangup(state.clone());
    axum::serve(listener, router(state)).with_graceful_shutdown(shutdown_signal()).await?;
    Ok(())
}

/// `kill -HUP`: read config.toml again without dropping connections.
fn spawn_reload_on_hangup(state: Shared) {
    #[cfg(unix)]
    tokio::spawn(async move {
        let Ok(mut hup) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()) else {
            return;
        };
        while hup.recv().await.is_some() {
            match state.reload() {
                Ok(()) => tracing::info!("config reloaded"),
                Err(e) => tracing::error!(error = %e, "config reload failed; keeping the old config"),
            }
        }
    });
    #[cfg(not(unix))]
    let _ = state;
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
