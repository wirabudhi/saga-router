//! saga-server — M0 HTTP surface.
//!
//! Endpoints (all dashboard-shaped, matching upstream `src/app/api/**`):
//! - `GET  /api/health`         — ok + `settingsDbReads` counter (cache proof)
//! - `GET  /api/version`        — `{currentVersion, latestVersion, hasUpdate}`
//! - `GET  /api/settings`        — merged defaults + public view, `Cache-Control: no-store`
//! - `PATCH /api/settings`       — DB write then cache swap
//! - `GET  /api/providers`       — `{connections: [...]}` secret-stripped
//! - `GET  /api/providers/:id`   — `{connection: ...}` or 404 `{error}`
//! - `GET  /api/combos`          — `{combos: [...]}`
//! - `GET  /api/keys`            — `{keys: [...]}` (upstream returns full key; UI masks client-side)

mod assets;
mod conn_shape;
pub mod proxy;
pub mod settings;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::routing::post;
use axum::{Json, Router};
use tower_http::services::ServeDir;
use serde_json::{json, Map, Value};

use saga_auth::{
    decide, decide_api_key, ApiKeyDecision, ApiKeyPolicy, AuthPolicy, Decision,
};
use saga_config::Config;
use saga_db::{Db, DbHandle};

use settings::SettingsCache;

static PROVIDERS_CATALOG_JSON: &str = include_str!("../../../catalog/providers.json");

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct AppState {
    pub db: DbHandle,
    pub settings: SettingsCache,
    pub policy: AuthPolicy,
    /// Dashboard sessions: random tokens issued by `/api/auth/login`.
    /// In memory on purpose: a restart logs everyone out.
    pub sessions: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Model resolver + shared upstream HTTP client for `/v1/*`.
    pub proxy: Arc<proxy::ProxyRuntime>,
}

pub type SharedState = Arc<AppState>;

pub fn build_state(db: DbHandle, settings: SettingsCache) -> SharedState {
    let proxy = proxy::build_runtime(&db);
    Arc::new(AppState {
        db,
        settings,
        policy: AuthPolicy::default(),
        sessions: std::sync::Mutex::new(std::collections::HashSet::new()),
        proxy,
    })
}

/// Build the HTTP surface: API routes first, then the UI fallback.
///
/// Order matters — the auth layer is applied *after* the fallback is attached,
/// so static pages go through the same gate as `/api/**` (M1 turns the gate on;
/// M0's policy allows everything).
pub fn build_router(state: SharedState) -> Router {
    if let Some(dist) = assets::locate() {
        build_router_with_assets(state, Some(dist))
    } else if assets::has_embedded_assets() {
        build_router_with_embedded_assets(state)
    } else {
        build_router_with_assets(state, None)
    }
}

fn base_api_router(state: &SharedState) -> Router<SharedState> {
    // `/v1/**` carries its own credential gate (upstream `dashboardGuard.js`
    // treats the prefix as public and each handler enforces the key). Scoping
    // the layer to this sub-router keeps the catch-all 404 below unauthenticated
    // — an unknown path is a 404, not a 401 that would mask a typo.
    let v1 = Router::new()
        .route(
            "/v1/chat/completions",
            axum::routing::post(proxy::chat_completions),
        )
        .route("/v1/messages", axum::routing::post(proxy::anthropic_messages))
        // OpenAI-compatible model list (the static catalog half of upstream's
        // union; see `saga_core::model_catalog`).
        .route("/v1/models", get(v1_models))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            v1_api_key_gate,
        ));

    v1.merge(
        Router::new()
            .route("/api/health", get(health))
            .route("/api/version", get(version))
            .route("/api/settings", get(get_settings).patch(patch_settings))
            .route("/api/auth/login", axum::routing::post(auth_login))
            .route("/api/auth/logout", axum::routing::post(auth_logout))
            .route("/api/auth/status", get(auth_status))
            .route("/api/providers", get(list_providers).post(create_provider))
            .route(
                "/api/providers/{id}",
                get(get_provider)
                    .put(update_provider)
                    .delete(delete_provider),
            )
            .route("/api/providers/catalog", get(get_providers_catalog))
            .route("/api/providers/{id}/test", post(test_provider_connection))
            .route("/api/combos", get(list_combos).post(create_combo))
            .route(
                "/api/combos/{id}",
                get(get_combo)
                    .put(update_combo)
                    .delete(delete_combo),
            )
            .route("/api/keys", get(list_keys).post(create_key))
            .route(
                "/api/keys/{id}",
                get(get_key)
                    .put(update_key)
                    .delete(delete_key),
            )
            .route("/api/usage/stats", get(get_usage_stats))
            .route("/api/usage/history", get(get_usage_history))
            .route("/api/models/availability", get(get_models_availability))
            .route("/api/models/test", post(test_model))
            .route(
                "/api/models/alias",
                get(get_model_aliases)
                    .put(set_model_alias)
                    .delete(delete_model_alias_query),
            )
            .route(
                "/api/models/alias/{key}",
                axum::routing::delete(delete_model_alias),
            )
            .route(
                "/api/proxy-pools",
                get(list_proxy_pools).post(create_proxy_pool),
            )
            .route(
                "/api/proxy-pools/{id}",
                get(get_proxy_pool)
                    .put(update_proxy_pool)
                    .delete(delete_proxy_pool),
            )
            .route(
                "/api/provider-nodes",
                get(list_provider_nodes).post(create_provider_node),
            )
            .route(
                "/api/provider-nodes/{id}",
                axum::routing::delete(delete_provider_node),
            )
            .route(
                "/api/settings/database",
                get(export_database).post(import_database),
            )
            // Unknown API paths must stay JSON, never fall through to the SPA shell.
            .route("/api/{*rest}", any(api_not_found))
            .route("/v1/{*rest}", any(api_not_found)),
    )
}

fn wrap_layers(router: Router<SharedState>, state: SharedState) -> Router {
    router
        .layer(axum::middleware::from_fn(cache_headers))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_gate,
        ))
        .layer(axum::middleware::from_fn(stamp_peer_address))
        .with_state(state)
}

/// Overwrite the peer-address headers with the real TCP peer.
///
/// Auth decides "is this request local?" from `x-9r-real-ip`. Those headers
/// must never come from the client: strip whatever was sent and stamp the
/// socket address. In-process callers (tests using `oneshot`) carry no
/// `ConnectInfo` and keep the headers they set.
async fn stamp_peer_address(
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let peer = req
        .extensions()
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip());
    if let Some(ip) = peer {
        let headers = req.headers_mut();
        headers.remove("x-9r-via-proxy");
        headers.remove("x-9r-real-ip");
        if let Ok(v) = axum::http::HeaderValue::from_str(&ip.to_string()) {
            headers.insert("x-9r-real-ip", v);
        }
    }
    next.run(req).await
}

/// The session token from the `auth_token` cookie, if any.
fn session_cookie(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().strip_prefix("auth_token="))
        .find(|t| !t.is_empty())
        .map(str::to_string)
}

/// True when the request carries a session issued by this process.
fn has_valid_session(state: &AppState, headers: &axum::http::HeaderMap) -> bool {
    match session_cookie(headers) {
        Some(token) => state.sessions.lock().map(|s| s.contains(&token)).unwrap_or(false),
        None => false,
    }
}

/// 256 bits from the OS RNG (two v4 UUIDs, 122 random bits each).
fn new_session_token() -> String {
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

/// Check a login password against the stored one.
///
/// A bcrypt hash (`$2…`) is verified with bcrypt; a plain stored value is
/// compared directly. With no password stored, `INITIAL_PASSWORD` is used if
/// set; otherwise login is refused (the dashboard stays loopback-only).
/// There is no built-in default password.
fn password_matches(stored: Option<&str>, given: &str) -> bool {
    if given.is_empty() {
        return false;
    }
    match stored.filter(|s| !s.is_empty()) {
        Some(hash) if hash.starts_with("$2") => bcrypt::verify(given, hash).unwrap_or(false),
        Some(plain) => constant_time_eq(plain.as_bytes(), given.as_bytes()),
        None => match std::env::var("INITIAL_PASSWORD") {
            Ok(initial) if !initial.is_empty() => {
                constant_time_eq(initial.as_bytes(), given.as_bytes())
            }
            _ => false,
        },
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Build the router with embedded UI assets.
pub fn build_router_with_embedded_assets(state: SharedState) -> Router {
    tracing::info!("serving embedded UI bundle");
    let router = base_api_router(&state).fallback(|uri: axum::http::Uri| async move {
        let path = uri.path();
        if !assets::is_asset_path(path) {
            let clean_path = path.trim_start_matches('/').trim_end_matches('/');
            let candidate = if clean_path.is_empty() {
                "index.html".to_string()
            } else {
                format!("{clean_path}/index.html")
            };
            let content = assets::get_embedded_asset(&candidate)
                .or_else(|| assets::get_embedded_asset("dashboard/index.html"));
            match content {
                Some(file) => (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    file.data,
                )
                    .into_response(),
                None => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": "UI shell unreadable" })),
                )
                    .into_response(),
            }
        } else {
            let clean_path = path.trim_start_matches('/');
            match assets::get_embedded_asset(clean_path) {
                Some(file) => {
                    let mime = file.metadata.mimetype();
                    (StatusCode::OK, [(header::CONTENT_TYPE, mime)], file.data).into_response()
                }
                None => (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "error": "Not found" })),
                )
                    .into_response(),
            }
        }
    });

    wrap_layers(router, state)
}

/// Same as [`build_router`] but with an explicit asset directory.
///
/// `None` reproduces the "UI not built yet" path; `Some(dir)` serves that
/// directory. Exposed so tests can assert both branches without depending on
/// whether `ui/dist` happens to exist in the working tree.
pub fn build_router_with_assets(state: SharedState, dist: Option<PathBuf>) -> Router {
    let api = base_api_router(&state);
    let router = match dist {
        Some(dist) => {
            tracing::info!(dir = %dist.display(), "serving UI bundle");
            let files = ServeDir::new(&dist).fallback(spa_shell(dist.clone()));
            api.fallback(move |uri: axum::http::Uri| {
                let dist = dist.clone();
                let files = files.clone();
                async move {
                    let path = uri.path();
                    if !assets::is_asset_path(path) {
                        let clean_path = path.trim_start_matches('/').trim_end_matches('/');
                        let candidate = dist.join(clean_path).join("index.html");
                        let target = if candidate.is_file() {
                            candidate
                        } else {
                            assets::spa_index(&dist)
                        };
                        match tokio::fs::read(&target).await {
                            Ok(bytes) => (
                                StatusCode::OK,
                                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                                bytes,
                            )
                                .into_response(),
                            Err(_) => (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(json!({ "error": "UI shell unreadable" })),
                            )
                                .into_response(),
                        }
                    } else {
                        use tower::ServiceExt;
                        match files
                            .oneshot(
                                axum::http::Request::builder()
                                    .uri(uri)
                                    .body(axum::body::Body::empty())
                                    .unwrap(),
                            )
                            .await
                        {
                            Ok(res) => res.map(axum::body::Body::new),
                            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                        }
                    }
                }
            })
        }
        None => api.fallback(missing_ui),
    };

    wrap_layers(router, state)
}

/// Serves `dashboard/index.html` for extension-less paths (client routes) and a
/// JSON 404 for anything that looks like a file request.
fn spa_shell(dist: PathBuf) -> axum::routing::MethodRouter {
    let index = assets::spa_index(&dist);
    any(move |uri: axum::http::Uri| {
        let index = index.clone();
        async move { spa_shell_response(&index, uri.path()).await }
    })
}

async fn spa_shell_response(index: &std::path::Path, path: &str) -> Response {
    if assets::is_asset_path(path) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Not found" })),
        )
            .into_response();
    }

    match tokio::fs::read(index).await {
        Ok(bytes) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            bytes,
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "UI shell unreadable" })),
        )
            .into_response(),
    }
}

/// Cache policy per surface. Hashed assets are immutable; HTML is revalidated;
/// API responses are never cached. Handlers that already set the header win.
async fn cache_headers(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let path = req.uri().path().to_owned();
    let mut res = next.run(req).await;

    if !res.headers().contains_key(header::CACHE_CONTROL) {
        let value = if path.starts_with("/_astro/") || path.starts_with("/favicon") {
            "public, max-age=31536000, immutable"
        } else if path.starts_with("/api/") || path.starts_with("/v1/") {
            "no-store"
        } else {
            "no-cache"
        };
        res.headers_mut()
            .insert(header::CACHE_CONTROL, header::HeaderValue::from_static(value));
    }
    res
}

/// No `ui/dist` on disk — say so instead of returning a blank 404.
async fn missing_ui() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": "UI bundle not found",
            "hint": format!(
                "Run `cd ui && npm run build` (expected `{}`), or set {} to its absolute path.",
                assets::DEFAULT_CANDIDATE,
                assets::DIST_ENV
            ),
        })),
    )
        .into_response()
}

/// Catch-all for `/api/**` and `/v1/**`: unknown routes are JSON 404s.
async fn api_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "Not found" })),
    )
        .into_response()
}

fn is_public_auth_path(path: &str) -> bool {
    path == "/api/auth/login"
        || path == "/api/auth/status"
        || path == "/api/auth/logout"
        || path == "/api/health"
        || path == "/api/version"
        || path == "/login"
        || path.starts_with("/login/")
        || path.starts_with("/_astro/")
        || path == "/favicon.svg"
        || path.starts_with("/providers/")
        || path.starts_with("/icons/")
        || assets::is_asset_path(path)
}

/// Auth middleware. Checks cookies against public allowlist and settings.requireLogin.
async fn auth_gate(
    State(state): State<SharedState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Result<axum::response::Response, StatusCode> {
    let path = req.uri().path();
    if is_public_auth_path(path) {
        return Ok(next.run(req).await);
    }
    let has_valid_token = has_valid_session(&state, req.headers());
    let is_loopback = req
        .headers()
        .get("x-9r-real-ip")
        .and_then(|v| v.to_str().ok())
        .map(|ip| ip.starts_with("127.0.0.") || ip == "::1" || ip.starts_with("::ffff:127."))
        .unwrap_or(true);
    let require_login = state
        .settings
        .get()
        .get("requireLogin")
        .and_then(Value::as_bool)
        .unwrap_or(state.policy.require_login);
    let policy = saga_auth::AuthPolicy {
        require_login,
        allow_loopback: state.policy.allow_loopback,
    };
    match decide(&policy, has_valid_token, is_loopback) {
        Decision::Allow => Ok(next.run(req).await),
        Decision::Deny(_) => Err(StatusCode::UNAUTHORIZED),
    }
}

/// Credential gate for the `/v1/**` surface.
///
/// Mirrors `canAccessPublicLlmApi` (`dashboardGuard.js:162-167`): a valid key
/// always passes, and a loopback request passes while `requireApiKey` is off.
/// Everything else is a 401 with an OpenAI-shaped error envelope.
async fn v1_api_key_gate(
    State(state): State<SharedState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    // A method the route does not serve is a 405, not an auth question —
    // upstream answers 405 before any handler runs. `route_layer` sits in
    // front of method dispatch, so pass those through untouched.
    if !v1_route_accepts(req.method(), req.uri().path()) {
        return next.run(req).await;
    }
    let required = state
        .settings
        .get()
        .get("requireApiKey")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let policy = ApiKeyPolicy {
        require_api_key: required,
        allow_local: true,
    };
    match decide_api_key(&state.db, &policy, req.headers(), req.uri().query()) {
        Ok(decision) if decision.is_allowed() => next.run(req).await,
        Ok(decision) => {
            let message = match decision {
                ApiKeyDecision::MissingKey => "Missing API key",
                _ => "Invalid API key",
            };
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "error": {
                        "message": message,
                        "type": "authentication_error",
                        "code": "invalid_api_key",
                    }
                })),
            )
                .into_response()
        }
        Err(error) => {
            tracing::error!(%error, "api key lookup failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "error": {
                        "message": "API key validation failed",
                        "type": "server_error",
                        "code": "internal_server_error",
                    }
                })),
            )
                .into_response()
        }
    }
}

/// Methods each registered `/v1` route serves.
fn v1_route_accepts(method: &axum::http::Method, path: &str) -> bool {
    use axum::http::Method;
    match path {
        "/v1/models" => method == Method::GET || method == Method::HEAD,
        "/v1/chat/completions" | "/v1/messages" => method == Method::POST,
        _ => true,
    }
}

// ── /v1/models ────────────────────────────────────────────────────────────

/// `GET /v1/models` — OpenAI list format.
///
/// `?kind=` narrows the list (`llm` is the chat-only view upstream defaults
/// to). The static catalog is the whole answer in M1: combos, custom models,
/// per-key ACL and live provider fetchers are the M2 union
/// (`v1/models/route.js:321-649`).
static ALL_MODELS_JSON: std::sync::LazyLock<bytes::Bytes> = std::sync::LazyLock::new(|| {
    let catalog = saga_core::global_catalog();
    let json = serde_json::to_string(&serde_json::json!({
        "object": "list",
        "data": catalog.list_models(),
    }))
    .expect("serialize all models");
    bytes::Bytes::from(json)
});

static LLM_MODELS_JSON: std::sync::LazyLock<bytes::Bytes> = std::sync::LazyLock::new(|| {
    let catalog = saga_core::global_catalog();
    let json = serde_json::to_string(&serde_json::json!({
        "object": "list",
        "data": catalog.list_models_of_kind("llm"),
    }))
    .expect("serialize llm models");
    bytes::Bytes::from(json)
});

async fn v1_models(uri: axum::http::Uri) -> Response {
    let kind = query_param(uri.query(), "kind");
    let body: bytes::Bytes = match kind.as_deref() {
        None => ALL_MODELS_JSON.clone(),
        Some("llm") => LLM_MODELS_JSON.clone(),
        Some(other) => {
            let catalog = saga_core::global_catalog();
            let data = catalog.list_models_of_kind(other);
            let json = serde_json::to_string(&serde_json::json!({
                "object": "list",
                "data": data,
            }))
            .unwrap_or_default();
            bytes::Bytes::from(json)
        }
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json"),
            // Upstream sends `Access-Control-Allow-Origin: *` on this route.
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        ],
        body,
    )
        .into_response()
}

/// First value of `name` in a raw query string.
fn query_param(query: Option<&str>, name: &str) -> Option<String> {
    query?
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

// ── handlers ──────────────────────────────────────────────────────────────

async fn health(State(_state): State<SharedState>) -> impl IntoResponse {
    Json(json!({
        "ok": true,
        // Cache proof: N GETs of /api/settings must leave this unchanged.
        "settingsDbReads": settings::SettingsCache::settings_db_reads(),
        "version": APP_VERSION,
    }))
}

async fn version() -> impl IntoResponse {
    // Upstream checks npm for `9router@latest` (api/version/route.js:56-61).
    // M0 stays offline: no update channel, latest == current.
    Json(json!({
        "currentVersion": APP_VERSION,
        "latestVersion": Value::Null,
        "hasUpdate": false,
    }))
}

async fn get_settings(State(state): State<SharedState>) -> impl IntoResponse {
    let snapshot = state.settings.get();
    let view = settings::public_settings_view(&snapshot);
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(Value::Object(view)),
    )
}

async fn patch_settings(
    State(state): State<SharedState>,
    Json(body): Json<Map<String, Value>>,
) -> Result<impl IntoResponse, StatusCode> {
    // Protected secrets must never be mass-assigned (route.js:13-14);
    // `SettingsCache::patch` strips them again at the DB boundary.
    let merged = state
        .settings
        .patch(&state.db, |raw| {
            for (k, v) in &body {
                raw.insert(k.clone(), v.clone());
            }
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let view = settings::public_settings_view(&merged);
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(Value::Object(view)),
    ))
}

async fn list_providers(State(state): State<SharedState>) -> impl IntoResponse {
    match state.db.provider_connections() {
        Ok(conns) => {
            // Node-name map for compatible providers (route.js:56-62).
            // M0 reads providerNodes rows directly; node type is stored in the
            // `type` column and the name in `name`.
            let node_map = read_node_name_map(&state.db);
            let safe = conn_shape::safe_connections(&conns, &node_map);
            Json(json!({ "connections": safe })).into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Failed to fetch providers" })),
        )
            .into_response(),
    }
}

fn read_node_name_map(db: &Db) -> Map<String, Value> {
    let mut map = Map::new();
    if let Ok(nodes) = db.kv_all("__provider_nodes_m0__") {
        for (k, v) in nodes {
            map.insert(k, v);
        }
    }
    map
}

async fn get_provider(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.provider_connection_by_id(&id) {
        Ok(Some(conn)) => Json(json!({
            "connection": conn_shape::to_provider_connection_response(&conn)
        }))
        .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Connection not found" })),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Failed to fetch connection" })),
        )
            .into_response(),
    }
}

async fn list_combos(State(state): State<SharedState>) -> impl IntoResponse {
    match state.db.combos() {
        Ok(combos) => Json(json!({ "combos": combos })).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Failed to fetch combos" })),
        )
            .into_response(),
    }
}

async fn list_keys(State(state): State<SharedState>) -> impl IntoResponse {
    match state.db.api_keys() {
        Ok(keys) => Json(json!({ "keys": keys })).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Failed to fetch keys" })),
        )
            .into_response(),
    }
}

// ── Auth Handlers ──────────────────────────────────────────────────────────

#[derive(serde::Deserialize)]
struct LoginPayload {
    password: Option<String>,
}

async fn auth_login(
    State(state): State<SharedState>,
    Json(body): Json<LoginPayload>,
) -> impl IntoResponse {
    let given = body.password.as_deref().unwrap_or("");
    let settings = state.settings.get();
    let is_valid = password_matches(settings.get("password").and_then(Value::as_str), given);

    if !is_valid {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CONTENT_TYPE, "application/json")],
            Json(json!({ "error": "Invalid password" })),
        )
            .into_response();
    }

    let token = new_session_token();
    if let Ok(mut sessions) = state.sessions.lock() {
        sessions.insert(token.clone());
    }
    let cookie = format!("auth_token={token}; Path=/; HttpOnly; SameSite=Strict");
    (
        StatusCode::OK,
        [
            (header::SET_COOKIE, cookie),
            (header::CONTENT_TYPE, "application/json".to_string()),
        ],
        Json(json!({ "ok": true })),
    )
        .into_response()
}

async fn auth_logout(
    State(state): State<SharedState>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    if let Some(token) = session_cookie(&headers) {
        if let Ok(mut sessions) = state.sessions.lock() {
            sessions.remove(&token);
        }
    }
    (
        StatusCode::OK,
        [
            (
                header::SET_COOKIE,
                "auth_token=; Path=/; HttpOnly; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
            ),
            (header::CONTENT_TYPE, "application/json"),
        ],
        Json(json!({ "ok": true })),
    )
}

async fn auth_status(
    State(state): State<SharedState>,
    req: axum::extract::Request,
) -> impl IntoResponse {
    let settings = state.settings.get();
    let require_login = settings
        .get("requireLogin")
        .and_then(Value::as_bool)
        .unwrap_or(state.policy.require_login);

    let has_valid_token = has_valid_session(&state, req.headers());

    let authenticated = if !require_login {
        true
    } else {
        has_valid_token
    };

    Json(json!({
        "authenticated": authenticated,
        "requireLogin": require_login,
    }))
}

// ── Provider Handlers ──────────────────────────────────────────────────────

async fn create_provider(
    State(state): State<SharedState>,
    Json(body): Json<Map<String, Value>>,
) -> impl IntoResponse {
    match state.db.create_provider_connection(&body) {
        Ok(conn) => (
            StatusCode::CREATED,
            Json(json!({
                "connection": conn_shape::to_provider_connection_response(&conn)
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("Failed to create provider connection: {e}") })),
        )
            .into_response(),
    }
}

async fn update_provider(
    State(state): State<SharedState>,
    Path(id): Path<String>,
    Json(body): Json<Map<String, Value>>,
) -> impl IntoResponse {
    match state.db.update_provider_connection(&id, &body) {
        Ok(Some(conn)) => Json(json!({
            "connection": conn_shape::to_provider_connection_response(&conn)
        }))
        .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Connection not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to update connection: {e}") })),
        )
            .into_response(),
    }
}

async fn delete_provider(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.delete_provider_connection(&id) {
        Ok(true) => Json(json!({ "message": "Connection deleted successfully" })).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Connection not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to delete connection: {e}") })),
        )
            .into_response(),
    }
}
async fn get_providers_catalog() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        PROVIDERS_CATALOG_JSON,
    )
        .into_response()
}

async fn test_provider_connection(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.provider_connection_by_id(&id) {
        Ok(Some(conn)) => {
            // Check if connection has API key, access token, or valid baseUrl
            let has_key = conn
                .get("apiKey")
                .and_then(Value::as_str)
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            let has_token = conn
                .get("accessToken")
                .and_then(Value::as_str)
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            let has_base_url = conn
                .get("providerSpecificData")
                .or_else(|| conn.get("data").and_then(|d| d.get("providerSpecificData")))
                .and_then(|d| d.get("baseUrl"))
                .and_then(Value::as_str)
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);

            let valid = has_key || has_token || has_base_url;
            let error = if valid {
                Value::Null
            } else {
                Value::String("No API key, access token, or base URL configured".to_string())
            };

            (
                StatusCode::OK,
                Json(json!({
                    "valid": valid,
                    "error": error,
                    "refreshed": false,
                })),
            )
                .into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Connection not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to fetch connection: {e}") })),
        )
            .into_response(),
    }
}


// ── Combo Handlers ─────────────────────────────────────────────────────────

#[derive(serde::Deserialize)]
struct ComboPayload {
    name: Option<String>,
    kind: Option<String>,
    models: Option<Vec<String>>,
}

async fn get_combo(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.combo_by_id(&id) {
        Ok(Some(combo)) => Json(combo).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Combo not found" })),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Failed to fetch combo" })),
        )
            .into_response(),
    }
}

async fn create_combo(
    State(state): State<SharedState>,
    Json(body): Json<ComboPayload>,
) -> impl IntoResponse {
    let name = match body.name.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => s,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Name is required" })),
            )
                .into_response()
        }
    };
    let models = body.models.unwrap_or_default();
    match state.db.create_combo(name, body.kind.as_deref(), &models) {
        Ok(combo) => (StatusCode::CREATED, Json(combo)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("Failed to create combo: {e}") })),
        )
            .into_response(),
    }
}

async fn update_combo(
    State(state): State<SharedState>,
    Path(id): Path<String>,
    Json(body): Json<ComboPayload>,
) -> impl IntoResponse {
    let name = body.name.as_deref().unwrap_or("");
    let models = body.models.unwrap_or_default();
    match state.db.update_combo(&id, name, body.kind.as_deref(), &models) {
        Ok(Some(combo)) => Json(combo).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Combo not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to update combo: {e}") })),
        )
            .into_response(),
    }
}

async fn delete_combo(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.delete_combo(&id) {
        Ok(true) => Json(json!({ "success": true })).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Combo not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to delete combo: {e}") })),
        )
            .into_response(),
    }
}

// ── Key Handlers ───────────────────────────────────────────────────────────

#[derive(serde::Deserialize)]
struct CreateKeyPayload {
    name: Option<String>,
    key: Option<String>,
    #[serde(rename = "machineId")]
    machine_id: Option<String>,
}

#[derive(serde::Deserialize)]
struct UpdateKeyPayload {
    name: Option<String>,
    #[serde(rename = "isActive")]
    is_active: Option<bool>,
}

async fn get_key(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.api_key_by_id(&id) {
        Ok(Some(key)) => Json(json!({ "key": key })).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Key not found" })),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Failed to fetch key" })),
        )
            .into_response(),
    }
}

async fn create_key(
    State(state): State<SharedState>,
    Json(body): Json<CreateKeyPayload>,
) -> impl IntoResponse {
    let (key_str, machine_id) = match body.key {
        Some(k) if !k.trim().is_empty() => (k, body.machine_id),
        _ => {
            let (k, _key_id, m) = saga_auth::generate_api_key(body.machine_id.as_deref());
            (k, Some(m))
        }
    };

    match state.db.create_api_key(
        body.name.as_deref(),
        &key_str,
        machine_id.as_deref(),
    ) {
        Ok(key_obj) => (StatusCode::CREATED, Json(key_obj)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("Failed to create API key: {e}") })),
        )
            .into_response(),
    }
}

async fn update_key(
    State(state): State<SharedState>,
    Path(id): Path<String>,
    Json(body): Json<UpdateKeyPayload>,
) -> impl IntoResponse {
    match state.db.update_api_key(&id, body.is_active, body.name.as_deref()) {
        Ok(Some(key)) => Json(json!({ "key": key })).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Key not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to update key: {e}") })),
        )
            .into_response(),
    }
}

async fn delete_key(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.delete_api_key(&id) {
        Ok(true) => Json(json!({ "message": "Key deleted successfully" })).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Key not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to delete key: {e}") })),
        )
            .into_response(),
    }
}
// ── Usage Handlers ──────────────────────────────────────────────────────────

async fn get_usage_stats(State(state): State<SharedState>) -> impl IntoResponse {
    match state.db.get_usage_stats() {
        Ok(stats) => Json(stats).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to get usage stats: {e}") })),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize, Default)]
struct HistoryQuery {
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn get_usage_history(
    State(state): State<SharedState>,
    Query(query): Query<HistoryQuery>,
) -> impl IntoResponse {
    let limit = query.limit.unwrap_or(50);
    let offset = query.offset.unwrap_or(0);
    match state.db.get_usage_history(limit, offset) {
        Ok(history) => Json(json!({ "history": history })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to get usage history: {e}") })),
        )
            .into_response(),
    }
}

// ── Model Availability & Alias Handlers ─────────────────────────────────────
#[derive(serde::Deserialize)]
struct TestModelPayload {
    model: String,
}

async fn test_model(
    State(state): State<SharedState>,
    Json(body): Json<TestModelPayload>,
) -> impl IntoResponse {
    let resolved = match state.proxy.resolver().resolve(&body.model) {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::OK,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let all_conns = match state.db.provider_connections() {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::OK,
                Json(json!({ "ok": false, "error": format!("Database error reading connections: {e}") })),
            )
                .into_response();
        }
    };

    let active_exists = all_conns.iter().any(|c| {
        c.get("provider").and_then(Value::as_str) == Some(&resolved.provider)
            && c.get("isActive").and_then(Value::as_bool).unwrap_or(false)
    });

    if !active_exists {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": false,
                "error": format!("No active connection configured for provider `{}`", resolved.provider),
            })),
        )
            .into_response();
    }

    let req: saga_core::wire::openai::ChatCompletionRequest = match serde_json::from_value(json!({
        "model": body.model,
        "messages": [{ "role": "user", "content": "ping" }],
        "max_tokens": 1,
    })) {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::OK,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let headers = axum::http::HeaderMap::new();
    let original_client_model = body.model.clone();

    match proxy::execute_single_model(
        &state,
        &resolved,
        false,
        saga_core::pipeline::ClientDialect::OpenAiChat,
        &headers,
        &original_client_model,
        |ctx| {
            let mut p = saga_core::pipeline::prepare_openai(state.proxy.resolver(), &req, ctx)?;
            p.client_model = original_client_model.clone();
            Ok(p)
        },
    )
    .await
    {
        Ok(_) => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
        Err(e) => (
            StatusCode::OK,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}


async fn get_models_availability(State(state): State<SharedState>) -> impl IntoResponse {
    let conns = match state.db.provider_connections() {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("Failed to get provider connections: {e}") })),
            )
                .into_response();
        }
    };

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;

    let mut models = Vec::new();
    let mut availability = Map::new();

    for conn in &conns {
        let provider = conn.get("provider").and_then(Value::as_str).unwrap_or("");
        let connection_id = conn.get("id").and_then(Value::as_str).unwrap_or("");
        let connection_name = conn.get("name").and_then(Value::as_str).unwrap_or("");
        let last_error = conn.get("lastError").and_then(Value::as_str);

        if let Some(obj) = conn.as_object() {
            for (k, v) in obj {
                if let Some(raw_model) = k.strip_prefix("modelLock_") {
                    let expiry_str = v.as_str();
                    let is_active = saga_core::routing::is_model_lock_active(expiry_str, now_ms);
                    let status = if is_active { "unavailable" } else { "available" };

                    models.push(json!({
                        "provider": provider,
                        "model": raw_model,
                        "status": status,
                        "connectionId": connection_id,
                        "connectionName": connection_name,
                        "lastError": last_error,
                        "lockExpiry": expiry_str,
                    }));

                    availability.insert(
                        raw_model.to_string(),
                        json!({
                            "provider": provider,
                            "status": status,
                            "available": !is_active,
                        }),
                    );
                }
            }
        }
    }

    let unavailable_count = models
        .iter()
        .filter(|m| m.get("status").and_then(Value::as_str) == Some("unavailable"))
        .count();

    Json(json!({
        "models": models,
        "unavailableCount": unavailable_count,
        "availability": availability,
    }))
    .into_response()
}

#[derive(serde::Deserialize)]
struct AliasPayload {
    alias: Option<String>,
    model: Option<String>,
    target: Option<String>,
}

#[derive(serde::Deserialize)]
struct AliasQuery {
    alias: Option<String>,
    key: Option<String>,
}

async fn get_model_aliases(State(state): State<SharedState>) -> impl IntoResponse {
    match state.db.model_aliases() {
        Ok(aliases) => Json(json!({ "aliases": aliases })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to get model aliases: {e}") })),
        )
            .into_response(),
    }
}

async fn set_model_alias(
    State(state): State<SharedState>,
    Json(body): Json<AliasPayload>,
) -> impl IntoResponse {
    let alias = match body.alias.as_deref().map(str::trim) {
        Some(a) if !a.is_empty() => a,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Alias is required" })),
            )
                .into_response();
        }
    };
    let target_owned = body.model.or(body.target);
    let target = match target_owned.as_deref().map(str::trim) {
        Some(m) if !m.is_empty() => m,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Target model is required" })),
            )
                .into_response();
        }
    };

    match state.db.set_model_alias(alias, target) {
        Ok(()) => Json(json!({
            "success": true,
            "alias": alias,
            "model": target,
        }))
        .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to set model alias: {e}") })),
        )
            .into_response(),
    }
}

async fn delete_model_alias(
    State(state): State<SharedState>,
    Path(key): Path<String>,
) -> impl IntoResponse {
    match state.db.delete_model_alias(&key) {
        Ok(true) => Json(json!({ "success": true })).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Model alias not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to delete model alias: {e}") })),
        )
            .into_response(),
    }
}

async fn delete_model_alias_query(
    State(state): State<SharedState>,
    Query(params): Query<AliasQuery>,
) -> impl IntoResponse {
    let key = params.alias.or(params.key);
    match key {
        Some(k) if !k.is_empty() => delete_model_alias(State(state), Path(k)).await.into_response(),
        _ => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Alias parameter is required" })),
        )
            .into_response(),
    }
}

// ── Proxy Pools Handlers ────────────────────────────────────────────────────

#[derive(serde::Deserialize)]
struct ProxyPoolQuery {
    #[serde(rename = "isActive")]
    is_active: Option<bool>,
}

async fn list_proxy_pools(
    State(state): State<SharedState>,
    Query(query): Query<ProxyPoolQuery>,
) -> impl IntoResponse {
    match state.db.proxy_pools() {
        Ok(mut pools) => {
            if let Some(active_only) = query.is_active {
                pools.retain(|p| p.get("isActive").and_then(Value::as_bool) == Some(active_only));
            }
            Json(json!({ "proxyPools": pools })).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to list proxy pools: {e}") })),
        )
            .into_response(),
    }
}

async fn get_proxy_pool(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.proxy_pool_by_id(&id) {
        Ok(Some(pool)) => Json(json!({ "proxyPool": pool })).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Proxy pool not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to get proxy pool: {e}") })),
        )
            .into_response(),
    }
}

async fn create_proxy_pool(
    State(state): State<SharedState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    match state.db.create_proxy_pool(&body) {
        Ok(pool) => (StatusCode::CREATED, Json(json!({ "proxyPool": pool }))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("Failed to create proxy pool: {e}") })),
        )
            .into_response(),
    }
}

async fn update_proxy_pool(
    State(state): State<SharedState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    match state.db.update_proxy_pool(&id, &body) {
        Ok(Some(pool)) => Json(json!({ "proxyPool": pool })).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Proxy pool not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to update proxy pool: {e}") })),
        )
            .into_response(),
    }
}

async fn delete_proxy_pool(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.delete_proxy_pool(&id) {
        Ok(true) => Json(json!({ "success": true })).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Proxy pool not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to delete proxy pool: {e}") })),
        )
            .into_response(),
    }
}

// ── provider nodes handlers ─────────────────────────────────────────────────

#[derive(serde::Deserialize)]
struct CreateProviderNodePayload {
    name: Option<String>,
    prefix: Option<String>,
    #[serde(rename = "baseUrl")]
    base_url: Option<String>,
    #[serde(rename = "type")]
    node_type: Option<String>,
    #[serde(rename = "apiType")]
    api_type: Option<String>,
}

async fn list_provider_nodes(State(state): State<SharedState>) -> impl IntoResponse {
    match state.db.provider_nodes() {
        Ok(nodes) => Json(json!({ "nodes": nodes })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to list provider nodes: {e}") })),
        )
            .into_response(),
    }
}

async fn create_provider_node(
    State(state): State<SharedState>,
    Json(body): Json<CreateProviderNodePayload>,
) -> impl IntoResponse {
    let mut node_obj = serde_json::Map::new();
    if let Some(name) = body.name {
        node_obj.insert("name".into(), json!(name));
    }
    if let Some(prefix) = body.prefix {
        node_obj.insert("prefix".into(), json!(prefix));
    }
    if let Some(base_url) = body.base_url {
        node_obj.insert("baseUrl".into(), json!(base_url));
    }
    if let Some(node_type) = body.node_type {
        node_obj.insert("type".into(), json!(node_type));
    }
    if let Some(api_type) = body.api_type {
        node_obj.insert("apiType".into(), json!(api_type));
    }

    match state.db.create_provider_node(&Value::Object(node_obj)) {
        Ok(node) => (
            StatusCode::CREATED,
            Json(json!({ "ok": true, "node": node })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("Failed to create provider node: {e}") })),
        )
            .into_response(),
    }
}

async fn delete_provider_node(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.delete_provider_node(&id) {
        Ok(true) => Json(json!({ "success": true })).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Provider node not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to delete provider node: {e}") })),
        )
            .into_response(),
    }
}

// ── Database Export / Import Handlers ───────────────────────────────────────

async fn export_database(State(state): State<SharedState>) -> impl IntoResponse {
    match state.db.export_database() {
        Ok(dump) => Json(dump).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to export database: {e}") })),
        )
            .into_response(),
    }
}

async fn import_database(
    State(state): State<SharedState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    match state.db.import_database(&body) {
        Ok(()) => {
            let _ = state.settings.reload(&state.db);
            Json(json!({ "success": true })).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to import database: {e}") })),
        )
            .into_response(),
    }
}

// ── main ──────────────────────────────────────────────────────────────────

pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "saga_server=info".into()),
        )
        .init();

    let cfg = Config::from_env();
    tracing::info!(
        data_dir = %cfg.data_dir.path.display(),
        db = %cfg.data_dir.data_file.display(),
        "starting saga-server {} (M0)", APP_VERSION
    );

    let db = match Db::open_existing(&cfg.data_dir) {
        Ok(db) => db,
        Err(_) => {
            tracing::info!("initializing database at {}", cfg.data_dir.data_file.display());
            let db = Db::open_or_create(&cfg.data_dir)?;
            db.ensure_schema()?;
            db
        }
    };
    let settings = SettingsCache::load(&db)?;
    let state = build_state(Arc::new(db), settings);

    let addr: SocketAddr = format!("{}:{}", cfg.listener.host, cfg.listener.port)
        .parse()
        .map_err(|e| format!("bad bind address: {e}"))?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    match assets::locate() {
        Some(dist) => tracing::info!(dir = %dist.display(), "ui bundle resolved from disk"),
        None if assets::has_embedded_assets() => {
            tracing::info!("serving self-contained embedded UI bundle");
        }
        None => tracing::warn!(
            "no ui bundle found ({}); run `cd ui && npm run build` to serve the dashboard",
            assets::DEFAULT_CANDIDATE
        ),
    }
    tracing::info!("listening on http://{addr}");

    axum::serve(
        listener,
        build_router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}
