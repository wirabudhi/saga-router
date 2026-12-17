//! `POST /v1/chat/completions`: resolve the model, then try each target and
//! each healthy account until one answers.

use std::time::Instant;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::Value;

use saga_config::{Account, ComboStrategy, Strategy, Target};
use saga_core::fallback::{self, Decision};
use saga_core::quirks::codebuddy;
use saga_core::shape::{self, Thinking};
use saga_core::sse::{self, PeekOutcome, Usage};
use saga_core::time::{now_ms, utc_day};
use saga_core::{build_request, CoreError, ProviderKind};
use saga_store::Cooldown;

use crate::health::ALL_MODELS;
use crate::tokens;
use crate::{authorize, error_response, Shared};

pub(crate) fn kind_of(k: saga_config::ProviderKind) -> ProviderKind {
    match k {
        saga_config::ProviderKind::Openai => ProviderKind::OpenAi,
        saga_config::ProviderKind::CodebuddyCn => ProviderKind::CodeBuddyCn,
        saga_config::ProviderKind::CodebuddyIntl => ProviderKind::CodeBuddyIntl,
    }
}

fn core_error_response(err: &CoreError) -> Response {
    let status = StatusCode::from_u16(err.status()).unwrap_or(StatusCode::BAD_GATEWAY);
    (status, axum::Json(err.to_openai_json())).into_response()
}

/// Accounts in the order to try them.
fn ordered_accounts<'a>(state: &'a Shared, provider: usize) -> Vec<&'a Account> {
    let mut accounts = state.config.active_accounts(provider);
    if state.config.providers[provider].strategy == Strategy::RoundRobin && accounts.len() > 1 {
        let start = state.health.next_cursor(provider) % accounts.len();
        accounts.rotate_left(start);
    }
    accounts
}

/// Run a store write off the async runtime; failures are only logged.
fn persist(state: &Shared, what: &'static str, f: impl FnOnce(&saga_store::Store) -> saga_store::Result<()> + Send + 'static) {
    let store = state.store.clone();
    tokio::task::spawn_blocking(move || {
        if let Err(e) = f(&store) {
            tracing::warn!(error = %e, "failed to save {what}");
        }
    });
}

struct Attempt<'a> {
    provider_id: &'a str,
    account: &'a str,
    model: &'a str,
}

fn record_usage(state: &Shared, a: &Attempt<'_>, ok: bool, usage: Option<Usage>) {
    let (provider, account, model) = (a.provider_id.to_string(), a.account.to_string(), a.model.to_string());
    let u = usage.unwrap_or_default();
    persist(state, "usage", move |s| {
        s.record_usage(&utc_day(now_ms()), &provider, &account, &model, ok, u.prompt_tokens, u.completion_tokens)
    });
}

/// Mark the attempt healthy again after a success.
fn mark_success(state: &Shared, a: &Attempt<'_>) {
    if state.health.clear(a.provider_id, a.account, a.model) {
        let (p, acc, m) = (a.provider_id.to_string(), a.account.to_string(), a.model.to_string());
        persist(state, "cooldown", move |s| s.clear_cooldown(&p, &acc, &m));
    }
}

/// Decide what a failure means for this account; store any cooldown.
fn mark_failure(state: &Shared, a: &Attempt<'_>, kind: ProviderKind, err: &CoreError) -> Decision {
    let now = now_ms();
    let level = state.health.backoff_level(a.provider_id, a.account, a.model);
    let status = match err {
        CoreError::Transport(_) | CoreError::Protocol(_) => 0,
        other => other.status(),
    };
    let text = match err {
        CoreError::Upstream { message, body, .. } => format!("{message} {}", body.as_deref().unwrap_or("")),
        other => other.message().to_string(),
    };
    let limit = kind.codebuddy().and_then(|_| codebuddy::rate_limit_from_error(err));
    let decision = match &limit {
        Some(l) => match l.cooldown_ms(now) {
            Some(ms) => Decision { fallback: true, cooldown_ms: ms, backoff_level: 0 },
            None => fallback::decide(429, &text, level, kind == ProviderKind::CodeBuddyIntl),
        },
        None => fallback::decide(status, &text, level, kind == ProviderKind::CodeBuddyIntl),
    };
    if decision.cooldown_ms > 0 {
        let model = if (401..=403).contains(&status) { ALL_MODELS } else { a.model };
        let c = Cooldown {
            provider: a.provider_id.to_string(),
            account: a.account.to_string(),
            model: model.to_string(),
            until_ms: now + decision.cooldown_ms as i64,
            backoff_level: decision.backoff_level,
            last_error: Some(err.message().chars().take(300).collect()),
        };
        state.health.set(c.clone());
        persist(state, "cooldown", move |s| s.put_cooldown(&c));
    }
    tracing::warn!(
        provider = a.provider_id, account = a.account, model = a.model,
        status = err.status(), cooldown_ms = decision.cooldown_ms, fallback = decision.fallback,
        "upstream failed: {}", err.message().chars().take(200).collect::<String>()
    );
    decision
}

enum Outcome {
    /// Answer the client with this.
    Done(Response),
    /// This account failed; the decision says whether to try the next one.
    Failed(CoreError, Decision),
    /// A combo model answered 200 with nothing in it: try the next model.
    Empty(String),
}

/// One combo entry or plain request, resolved, with its thinking override.
struct Planned {
    target: Target,
    thinking: Option<Thinking>,
}

/// Targets for what the client asked, in the order to try them, and whether
/// this is a combo (combos fall through on empty answers).
fn plan(state: &Shared, requested: &str, body: &Value) -> (Vec<Planned>, bool) {
    let (base, thinking) = shape::split_thinking_suffix(requested);
    let Some((index, combo)) = state.config.combo(base) else {
        let targets = state.config.resolve_entry(base);
        return (targets.into_iter().map(|target| Planned { target, thinking: thinking.clone() }).collect(), false);
    };
    let mut entries: Vec<&str> = combo.models.iter().map(String::as_str).collect();
    if combo.strategy == ComboStrategy::RoundRobin {
        let start = state.health.combo_start(index, entries.len(), combo.sticky_limit.unwrap_or(1));
        entries.rotate_left(start);
    }
    let mut planned: Vec<Planned> = entries
        .into_iter()
        .flat_map(|entry| {
            let (m, t) = shape::split_thinking_suffix(entry);
            let t = t.or_else(|| thinking.clone());
            state.config.resolve_entry(m).into_iter().map(move |target| Planned { target, thinking: t.clone() })
        })
        .collect();
    // Images in the request: models that can read them go first (stable).
    if shape::wants_vision(body) {
        planned.sort_by_key(|p| !shape::model_has_vision(&p.target.upstream_model));
    }
    (planned, true)
}

/// The client body as this target should receive it.
fn shape_for(kind: ProviderKind, model: &str, client_body: &Value, client_stream: bool, thinking: Option<Thinking>) -> Value {
    let mut body = client_body.clone();
    shape::apply_thinking(kind, model, &mut body, thinking);
    shape::inject_reasoning_content(model, &mut body);
    if kind == ProviderKind::OpenAi {
        shape::drop_stream_options_unless_streaming(&mut body, client_stream);
        shape::json_schema_to_prompt(&mut body);
    }
    body
}

pub async fn chat_completions(State(state): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(resp) = authorize(&state, &headers).await {
        return resp;
    }
    let client_body: Value = match serde_json::from_slice(&body) {
        Ok(v @ Value::Object(_)) => v,
        _ => return error_response(StatusCode::BAD_REQUEST, "invalid_json", "request body must be a JSON object"),
    };
    let Some(requested) = client_body.get("model").and_then(Value::as_str).map(str::to_string) else {
        return error_response(StatusCode::BAD_REQUEST, "missing_model", "`model` is required");
    };
    let client_stream = client_body.get("stream").and_then(Value::as_bool).unwrap_or(false);

    let (planned, is_combo) = plan(&state, &requested, &client_body);
    if planned.is_empty() {
        return error_response(
            StatusCode::NOT_FOUND,
            "model_not_found",
            &format!("model {requested:?} is not configured"),
        );
    }

    let started = Instant::now();
    let mut last_error: Option<CoreError> = None;
    let mut earliest_free: Option<i64> = None;

    for (i, Planned { target, thinking }) in planned.iter().enumerate() {
        let provider = &state.config.providers[target.provider];
        let kind = kind_of(provider.kind);
        // Combos move on from an empty answer unless this is the last model.
        let check_empty = is_combo && i + 1 < planned.len();
        let shaped = shape_for(kind, &target.upstream_model, &client_body, client_stream, thinking.clone());
        'accounts: for account in ordered_accounts(&state, target.provider) {
            let attempt = Attempt { provider_id: &provider.id, account: &account.name, model: &target.upstream_model };
            if let Some(until) = state.health.resting_until(&provider.id, &account.name, &target.upstream_model, now_ms()) {
                earliest_free = Some(earliest_free.map_or(until, |e| e.min(until)));
                continue;
            }
            let Some(mut token) = tokens::access_token(&state, target.provider, account).await else {
                tracing::warn!(provider = %provider.id, account = %account.name, "account has no token; skipped");
                continue;
            };
            let mut refreshed = false;
            loop {
                let request = build_request(
                    kind,
                    provider.base_url.as_deref(),
                    Some(&token),
                    &target.upstream_model,
                    &shaped,
                    client_stream,
                );
                let (spec, upstream_body) = match request {
                    Ok(r) => r,
                    Err(e) => return core_error_response(&e),
                };
                match try_once(&state, &attempt, kind, &spec, &upstream_body, client_stream, check_empty).await {
                    Outcome::Done(resp) => {
                        tracing::info!(
                            model = %requested, target = %target.display, account = %account.name,
                            status = resp.status().as_u16(), ms = started.elapsed().as_millis() as u64, "chat"
                        );
                        return resp;
                    }
                    Outcome::Empty(reason) => {
                        tracing::warn!(target = %target.display, account = %account.name, "empty answer ({reason}); trying the next model");
                        last_error = Some(CoreError::Protocol(format!("empty generation ({reason})")));
                        break 'accounts;
                    }
                    Outcome::Failed(err, decision) => {
                        // An expired OAuth token: renew it and retry this account once.
                        if !refreshed && err.status() == 401 && tokens::can_refresh(&state, target.provider, account) {
                            refreshed = true;
                            match tokens::refresh(&state, target.provider, account, Some(&token)).await {
                                Ok(fresh) => {
                                    token = fresh;
                                    if state.health.clear(&provider.id, &account.name, ALL_MODELS) {
                                        let (p, a) = (provider.id.clone(), account.name.clone());
                                        persist(&state, "cooldown", move |s| s.clear_cooldown(&p, &a, ALL_MODELS));
                                    }
                                    continue;
                                }
                                Err(e) => tracing::warn!(
                                    provider = %provider.id, account = %account.name,
                                    "token refresh failed: {}", e.message()
                                ),
                            }
                        }
                        if !decision.fallback {
                            return core_error_response(&err);
                        }
                        last_error = Some(err);
                        break;
                    }
                }
            }
        }
    }

    match last_error {
        Some(err) => core_error_response(&err),
        None => {
            let wait_s = earliest_free.map(|t| ((t - now_ms()).max(0) + 999) / 1000).unwrap_or(30);
            let mut resp = error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "all_accounts_resting",
                &format!("every account for {requested:?} is cooling down or has no token; retry in {wait_s}s"),
            );
            if let Ok(v) = HeaderValue::from_str(&wait_s.to_string()) {
                resp.headers_mut().insert(header::RETRY_AFTER, v);
            }
            resp
        }
    }
}

/// One upstream call with one account.
async fn try_once(
    state: &Shared,
    attempt: &Attempt<'_>,
    kind: ProviderKind,
    spec: &saga_core::RequestSpec,
    body: &Value,
    client_stream: bool,
    check_empty: bool,
) -> Outcome {
    let fail = |err: CoreError| {
        let decision = mark_failure(state, attempt, kind, &err);
        record_usage(state, attempt, false, None);
        Outcome::Failed(err, decision)
    };
    let resp = match state.upstream.send(spec, body).await {
        Ok(r) => r,
        Err(e) => return fail(e),
    };
    if !resp.is_success() {
        return fail(resp.into_error().await);
    }
    let is_event_stream = resp.is_event_stream;
    let mut stream = resp.body;
    if kind == ProviderKind::CodeBuddyCn {
        stream = codebuddy::normalize_cn_stream(stream);
    }

    if client_stream {
        if check_empty {
            let (outcome, replay) = sse::peek_for_content(stream, sse::PEEK_DEADLINE).await;
            stream = replay;
            if let PeekOutcome::Empty(finish) = outcome {
                if !sse::is_no_retry_finish(finish.as_deref()) {
                    record_usage(state, attempt, false, None);
                    return Outcome::Empty(finish.unwrap_or_else(|| "no content".into()));
                }
            }
        }
        // Committed: from here a failure can only end the stream.
        mark_success(state, attempt);
        let st = state.clone();
        let (p, a, m) = (attempt.provider_id.to_string(), attempt.account.to_string(), attempt.model.to_string());
        let tapped = sse::tap_usage(stream, move |usage| {
            record_usage(&st, &Attempt { provider_id: &p, account: &a, model: &m }, true, usage);
        });
        let content_type = if is_event_stream || kind.codebuddy().is_some() { "text/event-stream" } else { "application/json" };
        return Outcome::Done(Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::CACHE_CONTROL, "no-cache")
            .header("x-accel-buffering", "no")
            .body(Body::from_stream(tapped))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()));
    }

    let completion = if is_event_stream || spec.stream {
        sse::fold_to_completion(stream, attempt.model).await
    } else {
        let resp = saga_core::UpstreamResponse { status: 200, is_event_stream, body: stream };
        match resp.text(256 * 1024 * 1024).await {
            Ok(text) => serde_json::from_str::<Value>(&text)
                .map_err(|_| CoreError::Protocol("upstream returned invalid JSON".into())),
            Err(e) => Err(e),
        }
    };
    match completion {
        Ok(json) if check_empty && shape::is_zero_content(&json) => {
            record_usage(state, attempt, false, None);
            Outcome::Empty("no content".into())
        }
        Ok(json) => {
            mark_success(state, attempt);
            record_usage(state, attempt, true, Usage::from_json(&json));
            Outcome::Done((StatusCode::OK, axum::Json(json)).into_response())
        }
        Err(e) => fail(e),
    }
}
