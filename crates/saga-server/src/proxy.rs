//! `/v1/chat/completions` and `/v1/messages` — the proxy surface.
//!
//! Responsibilities, in order (docs/01 §3):
//! 1. parse the client body in its own dialect
//! 2. gate on the API key when `settings.requireApiKey` is on
//! 3. resolve `model` → provider + upstream model
//! 4. pick the connection row for that provider (single-account, M1 scope)
//! 5. hand off to `saga_core::pipeline` and frame the result
//!
//! Everything about *formats* lives in `saga-core`; this module only knows about
//! HTTP: status codes, SSE framing, and which headers to answer with.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::StreamExt;
use serde_json::{json, Map, Value};

use saga_core::pipeline::{
    execute_non_streaming, execute_streaming, prepare_anthropic, prepare_openai, ClientDialect,
    PreparedRequest, ProxyContext,
};
use saga_core::routing::{
    build_model_lock_key, check_fallback_error, format_epoch_ms_to_iso8601,
    select_connection_with_exclusions, AccountStrategy, ComboRotationState, ComboStrategy,
};
use saga_core::wire::anthropic::MessagesRequest;
use saga_core::wire::openai::{ApiError, ChatCompletionRequest};
use saga_core::{CoreError, HttpExecutor, ModelResolver, ResolvedModel};

use crate::SharedState;
/// Resolver + shared HTTP client for the proxy path.
///
/// Built once at startup. `ModelResolver` holds the `modelAliases` KV snapshot;
/// aliases change rarely, and a stale alias for the lifetime of a process is
/// the same trade-off the settings cache already makes (docs/07 §3 rule 4).
pub struct ProxyRuntime {
    resolver: ModelResolver,
    client: reqwest::Client,
    combo_rotations: Mutex<HashMap<String, ComboRotationState>>,
}
impl std::fmt::Debug for ProxyRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyRuntime")
            .field("aliases", &self.resolver.aliases().len())
            .finish()
    }
}

impl ProxyRuntime {
    pub fn new(aliases: std::collections::HashMap<String, String>) -> Result<Self, CoreError> {
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(60))
            .pool_idle_timeout(std::time::Duration::from_secs(90))
            .pool_max_idle_per_host(16)
            .build()
            .map_err(|e| CoreError::Transport(format!("http client build failed: {e}")))?;
        Ok(ProxyRuntime {
            resolver: ModelResolver::new(aliases),
            client,
            combo_rotations: Mutex::new(HashMap::new()),
        })
    }

    pub fn resolver(&self) -> &ModelResolver {
        &self.resolver
    }

    fn executor(&self, provider: &str) -> HttpExecutor {
        HttpExecutor::with_client(provider.to_string(), self.client.clone())
    }

    pub fn get_combo_models(
        &self,
        combo_name: &str,
        models: &[String],
        strategy: ComboStrategy,
        sticky_limit: u32,
    ) -> Vec<String> {
        if strategy != ComboStrategy::RoundRobin || models.len() <= 1 {
            return models.to_vec();
        }
        let mut lock = self.combo_rotations.lock().unwrap();
        let state = lock.entry(combo_name.to_string()).or_default();
        state.get_rotated_models(models, strategy, sticky_limit)
    }
}

/// Extract a caller credential from any of the four header/query shapes
/// upstream accepts (`dashboardGuard.js:145-152`). The implementation lives in
/// `saga-auth` so the `/v1/**` middleware and these handlers cannot drift.
pub use saga_auth::extract_api_key;

/// Gate on `settings.requireApiKey` for one handler, in the handler's own
/// dialect. Returns the validated key, or the error response to send instead.
///
/// The `/v1/**` middleware already rejected unauthenticated callers; this stays
/// because a handler must never rely on router shape for a security decision
/// (and because the middleware is scoped to registered routes only).
fn authorize(
    state: &SharedState,
    headers: &HeaderMap,
    query: Option<&str>,
) -> Result<Option<String>, Response> {
    let required = state
        .settings
        .get()
        .get("requireApiKey")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let key = extract_api_key(headers, query);

    if !required {
        return Ok(key);
    }
    let Some(key) = key else {
        return Err(openai_error(
            StatusCode::UNAUTHORIZED,
            ApiError::new(
                "Missing API key",
                "authentication_error",
                Some("invalid_api_key".into()),
            ),
        ));
    };
    // Checksum (when claimed) then one indexed lookup, never a table scan.
    let valid = saga_auth::validate_api_key(&state.db, &key).unwrap_or(false);
    if !valid {
        return Err(openai_error(
            StatusCode::UNAUTHORIZED,
            ApiError::new(
                "Invalid API key",
                "authentication_error",
                Some("invalid_api_key".into()),
            ),
        ));
    }
    Ok(Some(key))
}

fn determine_strategy(settings: &Map<String, Value>, provider: &str) -> AccountStrategy {
    let strat_str = settings
        .get("providerStrategies")
        .and_then(|ps| ps.get(provider))
        .and_then(|p| p.get("fallbackStrategy"))
        .and_then(Value::as_str)
        .or_else(|| settings.get("fallbackStrategy").and_then(Value::as_str));

    match strat_str {
        Some(s) if s.eq_ignore_ascii_case("round-robin") => AccountStrategy::RoundRobin,
        _ => AccountStrategy::FillFirst,
    }
}

fn get_sticky_limit(settings: &Map<String, Value>) -> u32 {
    settings
        .get("stickyRoundRobinLimit")
        .and_then(Value::as_u64)
        .unwrap_or(3) as u32
}

fn context_for_connection(conn: &Value) -> ProxyContext {
    let api_key = conn
        .get("apiKey")
        .or_else(|| conn.get("data").and_then(|d| d.get("apiKey")))
        .and_then(Value::as_str)
        .or_else(|| {
            conn.get("accessToken")
                .or_else(|| conn.get("data").and_then(|d| d.get("accessToken")))
                .and_then(Value::as_str)
        })
        .map(str::to_string);

    let base_url = conn
        .get("providerSpecificData")
        .or_else(|| conn.get("data").and_then(|d| d.get("providerSpecificData")))
        .and_then(|d| d.get("baseUrl"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let mut ctx = ProxyContext::new(api_key);
    if let Some(base) = base_url {
        ctx = ctx.with_base_url(base);
    }
    ctx
}


pub(crate) async fn execute_single_model<F>(
    state: &SharedState,
    resolved: &ResolvedModel,
    stream: bool,
    dialect: ClientDialect,
    headers: &HeaderMap,
    _original_client_model: &str,
    prepare_fn: F,
) -> Result<Response, CoreError>
where
    F: Fn(&ProxyContext) -> Result<PreparedRequest, CoreError>,
{
    let settings = state.settings.get();
    let strategy = determine_strategy(&settings, &resolved.provider);
    let sticky_limit = get_sticky_limit(&settings);

    let mut excluded_connection_ids: Vec<String> = Vec::new();
    let mut last_err = None;

    loop {
        let all_conns = state.db.provider_connections().map_err(|e| {
            CoreError::Transport(format!("database error reading connections: {e}"))
        })?;

        let provider_conns: Vec<Value> = all_conns
            .into_iter()
            .filter(|c| {
                c.get("provider").and_then(Value::as_str) == Some(&resolved.provider)
                    && c.get("isActive").and_then(Value::as_bool).unwrap_or(false)
            })
            .collect();

        if provider_conns.is_empty() {
            return Err(CoreError::InvalidRequest(format!(
                "No active connection configured for provider `{}`",
                resolved.provider
            )));
        }

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;

        let excluded_refs: Vec<&str> = excluded_connection_ids.iter().map(String::as_str).collect();
        let selected = select_connection_with_exclusions(
            &provider_conns,
            strategy,
            sticky_limit,
            None,
            &excluded_refs,
            &resolved.model,
            now_ms,
        );

        let Some(conn) = selected else {
            let message = if let Some(err) = &last_err {
                format!("All accounts unavailable or locked for {}: {err}", resolved.model)
            } else {
                format!("All accounts unavailable or locked for {}", resolved.model)
            };
            return Err(CoreError::upstream(429, message, None));
        };

        let conn_id = conn
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        let mut ctx = context_for_connection(conn);
        ctx = ctx.with_stream(stream);

        let prepared = prepare_fn(&ctx)?;
        let provider = prepared.resolved.provider.clone();
        let executor = state.proxy.executor(&provider);

        let result = if stream {
            match execute_streaming(&executor, prepared, dialect).await {
                Ok(resp) => Ok(sse_response(resp)),
                Err(e) => Err(e),
            }
        } else {
            match execute_non_streaming(&executor, prepared, dialect).await {
                Ok(done) => {
                    let prompt_tokens = done
                        .body
                        .get("usage")
                        .and_then(|u| u.get("prompt_tokens").or_else(|| u.get("input_tokens")))
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    let completion_tokens = done
                        .body
                        .get("usage")
                        .and_then(|u| u.get("completion_tokens").or_else(|| u.get("output_tokens")))
                        .and_then(Value::as_i64)
                        .unwrap_or(0);

                    let endpoint_str = match dialect {
                        ClientDialect::OpenAiChat => "/v1/chat/completions",
                        ClientDialect::AnthropicMessages => "/v1/messages",
                    };

                    let client_api_key = headers
                        .get("authorization")
                        .and_then(|h| h.to_str().ok())
                        .map(|s| s.trim_start_matches("Bearer ").trim())
                        .or_else(|| headers.get("x-api-key").and_then(|h| h.to_str().ok()))
                        .or_else(|| conn.get("apiKey").and_then(Value::as_str));

                    let usage_entry = json!({
                        "provider": resolved.provider,
                        "model": resolved.model,
                        "connectionId": conn_id,
                        "apiKey": client_api_key,
                        "endpoint": endpoint_str,
                        "promptTokens": prompt_tokens,
                        "completionTokens": completion_tokens,
                        "cost": 0.0,
                        "status": done.upstream_status as i64,
                    });
                    let _ = state.db.record_usage(&usage_entry);

                    Ok((StatusCode::OK, Json(done.body)).into_response())
                }
                Err(e) => Err(e),
            }
        };

        match result {
            Ok(response) => {
                let lock_key = build_model_lock_key(&resolved.model);
                if conn.get(&lock_key).is_some() && !conn_id.is_empty() {
                    let mut clear = Map::new();
                    clear.insert(lock_key, Value::Null);
                    let _ = state.db.update_provider_connection(&conn_id, &clear);
                }
                return Ok(response);
            }
            Err(err) => {
                // CodeBuddy reports its frequency limit (6004) as a client
                // error; treat it as a 429 with an exact reset when known.
                let codebuddy_limit = saga_core::quirks::codebuddy::variant(&resolved.provider)
                    .and_then(|_| saga_core::quirks::codebuddy::rate_limit_from_error(&err));
                let status = if codebuddy_limit.is_some() { 429 } else { err.status() };
                let text_for_rules = match &err {
                    CoreError::Upstream { message, body, .. } => {
                        if let Some(b) = body {
                            format!("{message} {b}")
                        } else {
                            message.clone()
                        }
                    }
                    CoreError::Transport(m)
                    | CoreError::Protocol(m)
                    | CoreError::InvalidModel(m)
                    | CoreError::InvalidRequest(m) => m.clone(),
                };
                let last_error_for_db = match &err {
                    CoreError::Upstream { message, .. } => message.clone(),
                    CoreError::Transport(m)
                    | CoreError::Protocol(m)
                    | CoreError::InvalidModel(m)
                    | CoreError::InvalidRequest(m) => m.clone(),
                };

                let backoff_level = conn
                    .get("backoffLevel")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32;

                let decision = match codebuddy_limit.as_ref().and_then(|l| l.cooldown_ms(now_ms)) {
                    Some(cooldown_ms) => saga_core::FallbackDecision {
                        should_fallback: true,
                        cooldown_ms,
                        new_backoff_level: 0,
                        request_scoped: false,
                    },
                    None => check_fallback_error(
                        status,
                        &text_for_rules,
                        backoff_level,
                        Some(&resolved.provider),
                    ),
                };

                if decision.should_fallback {
                    let lock_key = build_model_lock_key(&resolved.model);
                    let expiry_ms = now_ms + decision.cooldown_ms as i64;
                    let expiry_iso = format_epoch_ms_to_iso8601(expiry_ms);
                    let mut updates = Map::new();
                    updates.insert(lock_key, Value::String(expiry_iso));
                    updates.insert("testStatus".into(), json!("unavailable"));
                    updates.insert("lastError".into(), json!(last_error_for_db));
                    updates.insert("errorCode".into(), json!(status));
                    updates.insert("backoffLevel".into(), json!(decision.new_backoff_level));
                    if !conn_id.is_empty() {
                        let _ = state.db.update_provider_connection(&conn_id, &updates);
                        excluded_connection_ids.push(conn_id);
                    }
                    last_err = Some(err);
                } else {
                    return Err(err);
                }
            }
        }
    }
}

// ── handlers ────────────────────────────────────────────────────────────────

/// `POST /v1/chat/completions`
pub async fn chat_completions(
    State(state): State<SharedState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    body: axum::body::Bytes,
) -> Response {
    if let Err(denied) = authorize(&state, &headers, uri.query()) {
        return denied;
    }

    let request: ChatCompletionRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return openai_error(
                StatusCode::BAD_REQUEST,
                ApiError::invalid_request(format!("Invalid JSON body: {e}")),
            )
        }
    };
    let stream = request.wants_stream();

    let combo = match state.db.combo_by_name(&request.model) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, combo = %request.model, "failed to query combo");
            None
        }
    };

    if let Some(combo_val) = combo {
        let member_models: Vec<String> = combo_val
            .get("models")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        if member_models.is_empty() {
            return core_error_response(
                CoreError::InvalidRequest(format!("Combo `{}` has no member models", request.model)),
                ClientDialect::OpenAiChat,
            );
        }

        let combo_strategy = match combo_val.get("kind").and_then(Value::as_str) {
            Some("round-robin") => ComboStrategy::RoundRobin,
            Some("smart") => ComboStrategy::Smart,
            _ => ComboStrategy::Fallback,
        };

        let combo_sticky_limit = state
            .settings
            .get()
            .get("comboStickyRoundRobinLimit")
            .and_then(Value::as_u64)
            .unwrap_or(1) as u32;

        let models_to_try = state.proxy.get_combo_models(
            &request.model,
            &member_models,
            combo_strategy,
            combo_sticky_limit,
        );

        let mut last_err = None;
        for member_model in &models_to_try {
            let resolved = match state.proxy.resolver().resolve(member_model) {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(candidate = %member_model, error = %e, "failed to resolve combo candidate");
                    last_err = Some(e);
                    continue;
                }
            };

            let req = request.clone();
            let original_client_model = request.model.clone();
            let member_model_str = member_model.clone();

            match execute_single_model(
                &state,
                &resolved,
                stream,
                ClientDialect::OpenAiChat,
                &headers,
                &original_client_model,
                |ctx| {
                    let mut r = req.clone();
                    r.model = member_model_str.clone();
                    let mut p = prepare_openai(state.proxy.resolver(), &r, ctx)?;
                    p.client_model = original_client_model.clone();
                    Ok(p)
                },
            )
            .await
            {
                Ok(resp) => return resp,
                Err(e) => {
                    tracing::warn!(
                        combo = %request.model,
                        candidate = %member_model,
                        error = %e,
                        "combo candidate failed, falling back to next candidate"
                    );
                    last_err = Some(e);
                }
            }
        }

        let status = last_err.as_ref().map(|e| e.status()).unwrap_or(503);
        let message = format!(
            "All candidate models failed for combo `{}`: {}",
            request.model,
            last_err.as_ref().map(|e| e.to_string()).unwrap_or_default()
        );
        core_error_response(CoreError::upstream(status, message, None), ClientDialect::OpenAiChat)
    } else {
        let resolved = match state.proxy.resolver().resolve(&request.model) {
            Ok(r) => r,
            Err(e) => return core_error_response(e, ClientDialect::OpenAiChat),
        };
        let original_client_model = request.model.clone();
        let req = request.clone();

        match execute_single_model(
            &state,
            &resolved,
            stream,
            ClientDialect::OpenAiChat,
            &headers,
            &original_client_model,
            |ctx| {
                let mut p = prepare_openai(state.proxy.resolver(), &req, ctx)?;
                p.client_model = original_client_model.clone();
                Ok(p)
            },
        )
        .await
        {
            Ok(resp) => resp,
            Err(e) => core_error_response(e, ClientDialect::OpenAiChat),
        }
    }
}

/// `POST /v1/messages` (Anthropic wire format).
pub async fn anthropic_messages(
    State(state): State<SharedState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    body: axum::body::Bytes,
) -> Response {
    if let Err(_denied) = authorize(&state, &headers, uri.query()) {
        return anthropic_error(
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "Missing or invalid API key",
        );
    }

    let request: MessagesRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return anthropic_error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON body: {e}"),
            )
        }
    };
    let stream = request.wants_stream();

    let combo = match state.db.combo_by_name(&request.model) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, combo = %request.model, "failed to query combo");
            None
        }
    };

    if let Some(combo_val) = combo {
        let member_models: Vec<String> = combo_val
            .get("models")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        if member_models.is_empty() {
            return core_error_response(
                CoreError::InvalidRequest(format!("Combo `{}` has no member models", request.model)),
                ClientDialect::AnthropicMessages,
            );
        }

        let combo_strategy = match combo_val.get("kind").and_then(Value::as_str) {
            Some("round-robin") => ComboStrategy::RoundRobin,
            Some("smart") => ComboStrategy::Smart,
            _ => ComboStrategy::Fallback,
        };

        let combo_sticky_limit = state
            .settings
            .get()
            .get("comboStickyRoundRobinLimit")
            .and_then(Value::as_u64)
            .unwrap_or(1) as u32;

        let models_to_try = state.proxy.get_combo_models(
            &request.model,
            &member_models,
            combo_strategy,
            combo_sticky_limit,
        );

        let mut last_err = None;
        for member_model in &models_to_try {
            let resolved = match state.proxy.resolver().resolve(member_model) {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(candidate = %member_model, error = %e, "failed to resolve combo candidate");
                    last_err = Some(e);
                    continue;
                }
            };

            let req = request.clone();
            let original_client_model = request.model.clone();
            let member_model_str = member_model.clone();

            match execute_single_model(
                &state,
                &resolved,
                stream,
                ClientDialect::AnthropicMessages,
                &headers,
                &original_client_model,
                |ctx| {
                    let mut r = req.clone();
                    r.model = member_model_str.clone();
                    let mut p = prepare_anthropic(state.proxy.resolver(), &r, ctx)?;
                    p.client_model = original_client_model.clone();
                    Ok(p)
                },
            )
            .await
            {
                Ok(resp) => return resp,
                Err(e) => {
                    tracing::warn!(
                        combo = %request.model,
                        candidate = %member_model,
                        error = %e,
                        "combo candidate failed, falling back to next candidate"
                    );
                    last_err = Some(e);
                }
            }
        }

        let status = last_err.as_ref().map(|e| e.status()).unwrap_or(503);
        let message = format!(
            "All candidate models failed for combo `{}`: {}",
            request.model,
            last_err.as_ref().map(|e| e.to_string()).unwrap_or_default()
        );
        core_error_response(CoreError::upstream(status, message, None), ClientDialect::AnthropicMessages)
    } else {
        let resolved = match state.proxy.resolver().resolve(&request.model) {
            Ok(r) => r,
            Err(e) => return core_error_response(e, ClientDialect::AnthropicMessages),
        };
        let original_client_model = request.model.clone();
        let req = request.clone();

        match execute_single_model(
            &state,
            &resolved,
            stream,
            ClientDialect::AnthropicMessages,
            &headers,
            &original_client_model,
            |ctx| {
                let mut p = prepare_anthropic(state.proxy.resolver(), &req, ctx)?;
                p.client_model = original_client_model.clone();
                Ok(p)
            },
        )
        .await
        {
            Ok(resp) => resp,
            Err(e) => core_error_response(e, ClientDialect::AnthropicMessages),
        }
    }
}

// ── response framing ────────────────────────────────────────────────────────

/// Wrap a translated stream as `text/event-stream`.
fn sse_response(resp: saga_core::StreamingResponse) -> Response {
    let meter = resp.meter.clone();
    let provider = resp.resolved.provider.clone();
    let model = resp.client_model.clone();

    let body_provider = provider.clone();
    let body_model = model.clone();
    let body_stream = resp.stream.map(move |item| match item {
        Ok(bytes) => Ok::<_, std::io::Error>(bytes),
        Err(e) => {
            // The translator already emitted a dialect-appropriate error frame;
            // surface the cause in logs and close the stream.
            tracing::warn!(
                provider = %body_provider,
                model = %body_model,
                error = %e,
                "upstream stream failed"
            );
            Ok(bytes::Bytes::from(format!(
                "data: {}\n\n",
                json!({"error": {"message": e.to_string(), "type": "upstream_error"}})
            )))
        }
    });

    // Completion is logged when the stream is dropped (normal end, client
    // disconnect, or error), because that is when the metrics are final. A
    // drop guard avoids appending a zero-length frame just to run a log line.
    let guard = StreamCompletion {
        meter,
        provider,
        model,
    };
    let stream = body_stream.map(move |item| {
        // Capture the guard so it lives exactly as long as the stream.
        let _ = &guard;
        item
    });

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONNECTION, "keep-alive")
        // Disable proxy buffering so chunks reach the client as they arrive.
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Logs the final streaming metrics when the response body is dropped.
struct StreamCompletion {
    meter: saga_core::StreamMeter,
    provider: String,
    model: String,
}

impl Drop for StreamCompletion {
    fn drop(&mut self) {
        let snap = self.meter.stats().snapshot();
        tracing::debug!(
            provider = %self.provider,
            model = %self.model,
            upstream_events = snap.upstream_events,
            client_frames = snap.client_frames,
            bytes_out = snap.bytes_out,
            ttft_micros = snap.first_frame_micros,
            completed = snap.completed,
            "stream finished"
        );
    }
}

fn openai_error(status: StatusCode, error: ApiError) -> Response {
    (status, Json(json!({ "error": error }))).into_response()
}

fn anthropic_error(status: StatusCode, kind: &str, message: &str) -> Response {
    (
        status,
        Json(json!({
            "type": "error",
            "error": { "type": kind, "message": message }
        })),
    )
        .into_response()
}

/// Map a pipeline error into the envelope the *client* dialect expects.
fn core_error_response(error: CoreError, client: ClientDialect) -> Response {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::BAD_GATEWAY);
    if matches!(error, CoreError::Upstream { .. } | CoreError::Transport(_)) {
        tracing::warn!(status = %status, error = %error, "upstream request failed");
    }
    match client {
        ClientDialect::OpenAiChat => {
            let body = error.to_openai_body();
            (status, Json(serde_json::to_value(body).unwrap_or(Value::Null))).into_response()
        }
        ClientDialect::AnthropicMessages => (status, Json(error.to_anthropic_body())).into_response(),
    }
}

/// Load the `modelAliases` KV scope into a plain map for the resolver.
pub fn load_model_aliases(db: &saga_db::Db) -> std::collections::HashMap<String, String> {
    db.kv_all("modelAliases")
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(k, v)| match v {
            Value::String(s) => Some((k, s)),
            // Tolerate the `{provider, model}` object form upstream also accepts.
            Value::Object(o) => {
                let provider = o.get("provider").and_then(Value::as_str)?;
                let model = o.get("model").and_then(Value::as_str)?;
                Some((k, format!("{provider}/{model}")))
            }
            _ => None,
        })
        .collect()
}

/// Build the proxy runtime, defaulting to an empty alias table if the client
/// cannot be constructed (the proxy routes then return a clear 502).
pub fn build_runtime(db: &saga_db::Db) -> Arc<ProxyRuntime> {
    let aliases = load_model_aliases(db);
    match ProxyRuntime::new(aliases) {
        Ok(rt) => Arc::new(rt),
        Err(e) => {
            tracing::error!(error = %e, "proxy runtime unavailable");
            Arc::new(ProxyRuntime {
                resolver: ModelResolver::default(),
                client: reqwest::Client::new(),
                combo_rotations: Mutex::new(HashMap::new()),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn api_key_extraction_covers_all_header_shapes() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer sk-a"));
        assert_eq!(extract_api_key(&headers, None).as_deref(), Some("sk-a"));

        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", HeaderValue::from_static("sk-b"));
        assert_eq!(extract_api_key(&headers, None).as_deref(), Some("sk-b"));

        let mut headers = HeaderMap::new();
        headers.insert("x-goog-api-key", HeaderValue::from_static("sk-c"));
        assert_eq!(extract_api_key(&headers, None).as_deref(), Some("sk-c"));

        assert_eq!(
            extract_api_key(&HeaderMap::new(), Some("a=1&key=sk-d")).as_deref(),
            Some("sk-d")
        );
        assert_eq!(extract_api_key(&HeaderMap::new(), Some("a=1")), None);
    }

    #[test]
    fn non_bearer_authorization_is_ignored() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic abc"));
        assert_eq!(extract_api_key(&headers, None), None);
    }
}
