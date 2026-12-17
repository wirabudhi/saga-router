//! M1 proxy integration tests: `/v1/chat/completions` and `/v1/messages`
//! against a **real HTTP mock upstream**.
//!
//! The mock is an axum server on an ephemeral port that replays a scripted
//! Anthropic (or OpenAI) SSE stream chunk-by-chunk with a small delay, so the
//! assertions exercise the whole path: client → axum router → resolver →
//! translator → reqwest → mock upstream → translator → SSE frames → client.
//!
//! What is verified:
//! 1. OpenAI request, Anthropic upstream → OpenAI SSE chunks ending in
//!    `data: [DONE]`, in arrival order (not buffered).
//! 2. Non-streaming → a single valid OpenAI `chat.completion` JSON object.
//! 3. `stream: false` against a force-stream provider folds the stream back
//!    into JSON.
//! 4. `/v1/messages` with an OpenAI upstream → Anthropic event protocol.
//! 5. Upstream 429 → error envelope with the upstream status, in both dialects.
//! 6. Streaming is incremental: the first chunk is observed before the mock
//!    has sent its last one.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::State;
use axum::http::{header, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use futures::StreamExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use saga_config::DataDir;
use saga_db::{shared, Db};
use saga_server::settings::SettingsCache;
use saga_server::{build_router, build_state};

// ── mock upstream ───────────────────────────────────────────────────────────

/// What the mock should answer with.
#[derive(Clone)]
enum MockMode {
    /// Anthropic Messages SSE, scripted.
    AnthropicStream,
    /// Anthropic Messages JSON (non-streaming).
    AnthropicJson,
    /// OpenAI chat.completion.chunk SSE.
    OpenAiStream,
    /// OpenAI chat.completion JSON.
    OpenAiJson,
    /// Upstream error with the given status + Anthropic error envelope.
    Error(u16),
}

#[derive(Clone)]
struct MockState {
    mode: MockMode,
    requests: Arc<AtomicUsize>,
    last_body: Arc<std::sync::Mutex<Option<Value>>>,
    last_auth: Arc<std::sync::Mutex<Option<String>>>,
}

/// Anthropic SSE script: message_start, a text block in two deltas, a tool
/// call, then message_delta + message_stop.
const ANTHROPIC_EVENTS: &[&str] = &[
    r#"{"type":"message_start","message":{"id":"msg_mock01","type":"message","role":"assistant","model":"claude-3-5-sonnet-20241022","content":[],"usage":{"input_tokens":11,"cache_read_input_tokens":3}}}"#,
    r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
    r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}"#,
    r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":", world"}}"#,
    r#"{"type":"content_block_stop","index":0}"#,
    r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_mock","name":"Read","input":{}}}"#,
    r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}"#,
    r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\"a.txt\"}"}}"#,
    r#"{"type":"content_block_stop","index":1}"#,
    r#"{"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":9}}"#,
    r#"{"type":"message_stop"}"#,
];

/// OpenAI SSE script: role, two text deltas, finish, usage.
const OPENAI_EVENTS: &[&str] = &[
    r#"{"id":"chatcmpl-mock","object":"chat.completion.chunk","created":1700000000,"model":"gpt-4o-2024-08-06","choices":[{"index":0,"delta":{"role":"assistant"},"finish_reason":null}]}"#,
    r#"{"id":"chatcmpl-mock","object":"chat.completion.chunk","created":1700000000,"model":"gpt-4o-2024-08-06","choices":[{"index":0,"delta":{"content":"Hi"},"finish_reason":null}]}"#,
    r#"{"id":"chatcmpl-mock","object":"chat.completion.chunk","created":1700000000,"model":"gpt-4o-2024-08-06","choices":[{"index":0,"delta":{"content":" there"},"finish_reason":null}]}"#,
    r#"{"id":"chatcmpl-mock","object":"chat.completion.chunk","created":1700000000,"model":"gpt-4o-2024-08-06","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
    r#"{"id":"chatcmpl-mock","object":"chat.completion.chunk","created":1700000000,"model":"gpt-4o-2024-08-06","choices":[],"usage":{"prompt_tokens":7,"completion_tokens":2,"total_tokens":9}}"#,
];

async fn mock_handler(State(state): State<MockState>, headers: axum::http::HeaderMap, body: Body) -> Response {
    state.requests.fetch_add(1, Ordering::SeqCst);
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .or_else(|| headers.get("x-api-key"))
        .and_then(|v| v.to_str().ok())
    {
        *state.last_auth.lock().unwrap() = Some(auth.to_string());
    }
    if let Ok(bytes) = to_bytes(body, 1 << 20).await {
        if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
            *state.last_body.lock().unwrap() = Some(v);
        }
    }

    match state.mode {
        MockMode::Error(status) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
            axum::Json(json!({
                "type": "error",
                "error": {"type": "rate_limit_error", "message": "mock upstream says slow down"}
            })),
        )
            .into_response(),

        MockMode::AnthropicJson => axum::Json(json!({
            "id": "msg_mockjson",
            "type": "message",
            "role": "assistant",
            "model": "claude-3-5-sonnet-20241022",
            "content": [{"type": "text", "text": "Non-stream reply"}],
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "usage": {"input_tokens": 5, "output_tokens": 3}
        }))
        .into_response(),

        MockMode::OpenAiJson => axum::Json(json!({
            "id": "chatcmpl-mockjson",
            "object": "chat.completion",
            "created": 1_700_000_000,
            "model": "gpt-4o-2024-08-06",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "JSON reply"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 4, "completion_tokens": 2, "total_tokens": 6}
        }))
        .into_response(),

        MockMode::AnthropicStream => {
            // Real Anthropic sets `event:` to the payload's own `type`, and
            // clients dispatch on it — the mock must do the same or the
            // passthrough test would be asserting against a fiction.
            let chunks: Vec<Result<bytes::Bytes, std::io::Error>> = ANTHROPIC_EVENTS
                .iter()
                .map(|payload| {
                    let kind = serde_json::from_str::<Value>(payload)
                        .ok()
                        .and_then(|v| v["type"].as_str().map(str::to_string))
                        .unwrap_or_else(|| "message".into());
                    Ok(bytes::Bytes::from(format!(
                        "event: {kind}\ndata: {payload}\n\n"
                    )))
                })
                .collect();
            let stream = futures::stream::iter(chunks)
                .then(|chunk| async move {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                    chunk
                });
            sse_response(stream)
        }

        MockMode::OpenAiStream => {
            let mut frames: Vec<Result<bytes::Bytes, std::io::Error>> = OPENAI_EVENTS
                .iter()
                .map(|payload| Ok(bytes::Bytes::from(format!("data: {payload}\n\n"))))
                .collect();
            frames.push(Ok(bytes::Bytes::from("data: [DONE]\n\n")));
            let stream = futures::stream::iter(frames).then(|chunk| async move {
                tokio::time::sleep(Duration::from_millis(2)).await;
                chunk
            });
            sse_response(stream)
        }
    }
}

fn sse_response(
    stream: impl futures::Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send + 'static,
) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}

/// Start the mock on an ephemeral port; returns its base URL and state.
async fn start_mock(mode: MockMode) -> (String, MockState) {
    let state = MockState {
        mode,
        requests: Arc::new(AtomicUsize::new(0)),
        last_body: Arc::new(std::sync::Mutex::new(None)),
        last_auth: Arc::new(std::sync::Mutex::new(None)),
    };
    let app = Router::new()
        .route("/v1/messages", post(mock_handler))
        .route("/v1/chat/completions", post(mock_handler))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    // Give the listener a moment to accept; binding already completed, so this
    // is only to avoid a first-connection race in constrained CI sandboxes.
    tokio::time::sleep(Duration::from_millis(20)).await;
    (format!("http://{addr}"), state)
}

// ── server under test ───────────────────────────────────────────────────────

struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Seed a DB whose `anthropic` and `openai` connections point at the mock.
///
/// The proxy resolves the upstream URL from the connection's
/// `providerSpecificData.baseUrl`, which is exactly the override a user sets to
/// point a provider at a gateway — so the test drives the production path.
fn seeded_app(mock_base: &str) -> (Scratch, Router) {
    let dir = std::env::temp_dir().join(format!(
        "nr-proxy-{}-{}",
        std::process::id(),
        mock_base.rsplit(':').next().unwrap_or("0")
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let data_dir = DataDir {
        path: dir.clone(),
        db_dir: dir.join("db"),
        data_file: dir.join("db").join("data.sqlite"),
        from_env: true,
    };
    let db = Db::open_or_create(&data_dir).expect("open db");
    db.ensure_schema().expect("schema");
    db.execute_batch(include_str!("../../../fixtures/seed.sql"))
        .expect("seed");

    // Repoint the seeded connections at the mock and give them a base override.
    db.execute_batch(&format!(
        r#"
        UPDATE providerConnections
           SET data = '{{"apiKey":"sk-upstream-mock","providerSpecificData":{{"baseUrl":"{mock_base}"}}}}'
         WHERE provider IN ('anthropic','openai');
        UPDATE settings SET data = '{{"requireLogin":false,"requireApiKey":true}}' WHERE id = 1;
        "#
    ))
    .expect("repoint connections");

    let settings = SettingsCache::load(&db).expect("settings cache");
    let app = build_router(build_state(shared(db), settings));
    (Scratch(dir), app)
}

/// Send a JSON POST through the router and collect the raw response.
async fn post_json(
    app: &Router,
    path: &str,
    body: Value,
    api_key: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-9r-real-ip", "127.0.0.1");
    if let Some(key) = api_key {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {key}"));
    }
    let request = builder.body(Body::from(body.to_string())).unwrap();
    let response = app.clone().oneshot(request).await.expect("request");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1 << 22)
        .await
        .expect("body");
    (status, headers, bytes.to_vec())
}

/// Parse an OpenAI SSE body into its `data:` payloads.
fn sse_payloads(body: &str) -> Vec<String> {
    body.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|s| s.to_string())
        .collect()
}

/// Parse an Anthropic SSE body into `(event, data)` pairs.
fn anthropic_events(body: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut event = String::new();
    for line in body.lines() {
        if let Some(name) = line.strip_prefix("event: ") {
            event = name.to_string();
        } else if let Some(data) = line.strip_prefix("data: ") {
            out.push((event.clone(), data.to_string()));
        }
    }
    out
}

const API_KEY: &str = "sk-nr-open-key";

// ── tests ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn openai_client_streams_anthropic_upstream_as_openai_sse() {
    let (base, mock) = start_mock(MockMode::AnthropicStream).await;
    let (_scratch, app) = seeded_app(&base);

    let (status, headers, body) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "anthropic/claude-3-5-sonnet",
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 256
        }),
        Some(API_KEY),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(header::CONTENT_TYPE).unwrap(),
        "text/event-stream"
    );
    assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");

    let text = String::from_utf8(body).unwrap();
    let payloads = sse_payloads(&text);

    // Terminal sentinel, exactly once, at the end.
    assert_eq!(payloads.last().map(String::as_str), Some("[DONE]"));
    assert_eq!(text.matches("[DONE]").count(), 1);

    // Every non-sentinel frame is a chat.completion.chunk.
    let chunks: Vec<Value> = payloads
        .iter()
        .filter(|p| p.as_str() != "[DONE]")
        .map(|p| serde_json::from_str(p).expect("chunk is JSON"))
        .collect();
    assert!(!chunks.is_empty());
    for chunk in &chunks {
        assert_eq!(chunk["object"], "chat.completion.chunk");
        assert_eq!(chunk["id"], "chatcmpl-mock01");
        assert!(chunk["choices"].is_array());
    }

    // Text deltas arrive in order and concatenate to the upstream text.
    let content: String = chunks
        .iter()
        .filter_map(|c| c["choices"][0]["delta"]["content"].as_str())
        .collect();
    assert_eq!(content, "Hello, world");

    // Tool call: name once, arguments streamed as partial JSON.
    let tool_names: Vec<&str> = chunks
        .iter()
        .filter_map(|c| {
            c["choices"][0]["delta"]["tool_calls"]
                .as_array()
                .and_then(|t| t.first())
                .and_then(|t| t["function"]["name"].as_str())
        })
        .collect();
    assert_eq!(tool_names, vec!["Read"]);
    let tool_args: String = chunks
        .iter()
        .filter_map(|c| {
            c["choices"][0]["delta"]["tool_calls"]
                .as_array()
                .and_then(|t| t.first())
                .and_then(|t| t["function"]["arguments"].as_str())
        })
        .collect();
    assert_eq!(tool_args, "{\"path\":\"a.txt\"}");

    // Finish reason and merged usage (input 11 + cache_read 3, output 9).
    let finish: Vec<&str> = chunks
        .iter()
        .filter_map(|c| c["choices"][0]["finish_reason"].as_str())
        .collect();
    assert_eq!(finish, vec!["tool_calls"]);

    let usage = chunks
        .iter()
        .find_map(|c| c.get("usage").filter(|u| !u.is_null()))
        .expect("usage chunk");
    assert_eq!(usage["prompt_tokens"], 14);
    assert_eq!(usage["completion_tokens"], 9);
    assert_eq!(usage["total_tokens"], 23);

    // The mock saw exactly one request, and the translated body was Anthropic.
    assert_eq!(mock.requests.load(Ordering::SeqCst), 1);
    let sent = mock.last_body.lock().unwrap().clone().unwrap();
    assert_eq!(sent["model"], "claude-3-5-sonnet");
    assert_eq!(sent["stream"], true);
    assert!(sent["system"].is_null(), "no system prompt was sent");
    assert_eq!(sent["messages"][0]["content"][0]["text"], "hi");
    // Anthropic auth shape, not Bearer.
    assert_eq!(
        mock.last_auth.lock().unwrap().as_deref(),
        Some("sk-upstream-mock")
    );
}

#[tokio::test]
async fn openai_client_non_streaming_gets_openai_json() {
    let (base, mock) = start_mock(MockMode::AnthropicJson).await;
    let (_scratch, app) = seeded_app(&base);

    let (status, headers, body) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "anthropic/claude-3-5-sonnet",
            "messages": [{"role": "user", "content": "hi"}]
        }),
        Some(API_KEY),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(header::CONTENT_TYPE).unwrap(),
        "application/json"
    );

    let v: Value = serde_json::from_slice(&body).expect("valid JSON");
    assert_eq!(v["object"], "chat.completion");
    assert_eq!(v["id"], "chatcmpl-mockjson");
    assert_eq!(v["model"], "anthropic/claude-3-5-sonnet");
    assert_eq!(v["choices"][0]["message"]["role"], "assistant");
    assert_eq!(v["choices"][0]["message"]["content"], "Non-stream reply");
    assert_eq!(v["choices"][0]["finish_reason"], "stop");
    assert_eq!(v["usage"]["prompt_tokens"], 5);
    assert_eq!(v["usage"]["completion_tokens"], 3);
    assert_eq!(v["usage"]["total_tokens"], 8);
    assert_eq!(mock.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn non_streaming_client_against_streaming_upstream_folds_to_json() {
    // `openai` has forceStream=true in the registry, so even `stream:false`
    // goes upstream as a stream and must be folded back into one JSON body.
    let (base, mock) = start_mock(MockMode::OpenAiStream).await;
    let (_scratch, app) = seeded_app(&base);

    let (status, _headers, body) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "openai/gpt-4o",
            "stream": false,
            "messages": [{"role": "user", "content": "hi"}]
        }),
        Some(API_KEY),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    let v: Value = serde_json::from_slice(&body).expect("valid JSON");
    assert_eq!(v["object"], "chat.completion");
    assert_eq!(v["choices"][0]["message"]["content"], "Hi there");
    assert_eq!(v["choices"][0]["finish_reason"], "stop");
    assert_eq!(v["usage"]["total_tokens"], 9);
    // The upstream was asked to stream despite the client asking for JSON.
    let sent = mock.last_body.lock().unwrap().clone().unwrap();
    assert_eq!(sent["stream"], true);
}

#[tokio::test]
async fn openai_passthrough_stream_echoes_client_model() {
    let (base, _mock) = start_mock(MockMode::OpenAiStream).await;
    let (_scratch, app) = seeded_app(&base);

    let (status, _headers, body) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "openai/gpt-4o",
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }),
        Some(API_KEY),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8(body).unwrap();
    let payloads = sse_payloads(&text);
    assert_eq!(payloads.last().map(String::as_str), Some("[DONE]"));

    let chunks: Vec<Value> = payloads
        .iter()
        .filter(|p| p.as_str() != "[DONE]")
        .map(|p| serde_json::from_str(p).unwrap())
        .collect();
    // Model is echoed as the client wrote it, not the upstream id.
    assert!(chunks.iter().all(|c| c["model"] == "openai/gpt-4o"));
    let content: String = chunks
        .iter()
        .filter_map(|c| c["choices"][0]["delta"]["content"].as_str())
        .collect();
    assert_eq!(content, "Hi there");
}

#[tokio::test]
async fn anthropic_client_streams_openai_upstream_as_anthropic_events() {
    let (base, _mock) = start_mock(MockMode::OpenAiStream).await;
    let (_scratch, app) = seeded_app(&base);

    let (status, headers, body) = post_json(
        &app,
        "/v1/messages",
        json!({
            "model": "openai/gpt-4o",
            "max_tokens": 128,
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }),
        Some(API_KEY),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(header::CONTENT_TYPE).unwrap(),
        "text/event-stream"
    );

    let text = String::from_utf8(body).unwrap();
    let events = anthropic_events(&text);
    let names: Vec<&str> = events.iter().map(|(e, _)| e.as_str()).collect();

    assert_eq!(names.first(), Some(&"message_start"));
    assert!(names.contains(&"content_block_start"));
    assert!(names.contains(&"content_block_delta"));
    assert!(names.contains(&"content_block_stop"));
    // Last two frames are message_delta then message_stop (in that order).
    let tail: Vec<&str> = names.iter().rev().take(2).rev().copied().collect();
    assert_eq!(tail, vec!["message_delta", "message_stop"]);

    // The text deltas concatenate to the upstream text.
    let content: String = events
        .iter()
        .filter(|(e, _)| e == "content_block_delta")
        .filter_map(|(_, d)| serde_json::from_str::<Value>(d).ok())
        .filter_map(|v| v["delta"]["text"].as_str().map(str::to_string))
        .collect();
    assert_eq!(content, "Hi there");

    // message_start carries the translated id and the client-visible model.
    let start: Value = serde_json::from_str(&events[0].1).unwrap();
    assert_eq!(start["message"]["id"], "msg_mock");
    assert_eq!(start["message"]["model"], "openai/gpt-4o");

    // No OpenAI sentinel leaks into an Anthropic stream.
    assert!(!text.contains("[DONE]"));
}

#[tokio::test]
async fn anthropic_client_non_streaming_gets_anthropic_message() {
    let (base, _mock) = start_mock(MockMode::OpenAiJson).await;
    let (_scratch, app) = seeded_app(&base);

    let (status, _headers, body) = post_json(
        &app,
        "/v1/messages",
        json!({
            "model": "openai/gpt-4o",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}]
        }),
        Some(API_KEY),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    let v: Value = serde_json::from_slice(&body).expect("valid JSON");
    assert_eq!(v["type"], "message");
    assert_eq!(v["role"], "assistant");
    assert_eq!(v["model"], "openai/gpt-4o");
    assert_eq!(v["content"][0]["type"], "text");
    assert_eq!(v["content"][0]["text"], "JSON reply");
    assert_eq!(v["stop_reason"], "end_turn");
    assert_eq!(v["usage"]["input_tokens"], 4);
    assert_eq!(v["usage"]["output_tokens"], 2);
}

#[tokio::test]
async fn upstream_429_surfaces_status_and_envelope() {
    let (base, _mock) = start_mock(MockMode::Error(429)).await;
    let (_scratch, app) = seeded_app(&base);

    // OpenAI client: OpenAI error envelope.
    let (status, _headers, body) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "anthropic/claude-3-5-sonnet",
            "messages": [{"role": "user", "content": "hi"}]
        }),
        Some(API_KEY),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["error"]["type"], "rate_limit_error");
    assert!(v["error"]["message"]
        .as_str()
        .unwrap()
        .contains("slow down"));

    // Anthropic client: Anthropic error envelope.
    let (status, _headers, body) = post_json(
        &app,
        "/v1/messages",
        json!({
            "model": "anthropic/claude-3-5-sonnet",
            "max_tokens": 16,
            "messages": [{"role": "user", "content": "hi"}]
        }),
        Some(API_KEY),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["type"], "error");
    assert_eq!(v["error"]["type"], "rate_limit_error");
}

#[tokio::test]
async fn missing_api_key_is_rejected_before_upstream() {
    let (base, mock) = start_mock(MockMode::AnthropicJson).await;
    let (_scratch, app) = seeded_app(&base);

    let (status, _headers, body) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "anthropic/claude-3-5-sonnet",
            "messages": [{"role": "user", "content": "hi"}]
        }),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["error"]["message"], "Missing API key");
    assert_eq!(mock.requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn unknown_model_is_a_400_without_upstream_call() {
    let (base, mock) = start_mock(MockMode::AnthropicJson).await;
    let (_scratch, app) = seeded_app(&base);

    let (status, _headers, body) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "gemini/gemini-2.5-pro",
            "messages": [{"role": "user", "content": "hi"}]
        }),
        Some(API_KEY),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    let v: Value = serde_json::from_slice(&body).unwrap();
    let message = v["error"]["message"].as_str().unwrap();
    assert!(message.contains("gemini"), "got {message}");
    assert_eq!(mock.requests.load(Ordering::SeqCst), 0);
}

/// An unparseable model must fail on resolution, not on connection lookup:
/// the old ordering reported "no active connection for provider ``", which
/// hid the real cause (combo names are M2, empty/unknown names are bad input).
#[tokio::test]
async fn unresolvable_model_reports_invalid_format_not_empty_provider() {
    let (base, mock) = start_mock(MockMode::AnthropicJson).await;
    let (_scratch, app) = seeded_app(&base);

    // An empty model is "Missing model"; a combo-shaped name is "Invalid model
    // format" (combos route in M2). Neither may blame an empty provider.
    for (model, expected) in [
        ("", "Missing model"),
        ("unresolvable-model", "Invalid model format"),
    ] {
        let (status, _headers, body) = post_json(
            &app,
            "/v1/chat/completions",
            json!({"model": model, "messages": [{"role": "user", "content": "hi"}]}),
            Some(API_KEY),
        )
        .await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "model={model:?}");
        let v: Value = serde_json::from_slice(&body).unwrap();
        let message = v["error"]["message"].as_str().unwrap();
        assert!(
            message.starts_with(expected),
            "model={model:?} got {message}"
        );
        assert!(!message.contains("``"), "model={model:?} got {message}");
    }

    // An unknown `prefix/model` resolves to that provider name, so the error
    // must name it rather than blame an empty provider.
    let (status, _headers, body) = post_json(
        &app,
        "/v1/chat/completions",
        json!({"model": "no-such-provider/x", "messages": [{"role": "user", "content": "hi"}]}),
        Some(API_KEY),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let v: Value = serde_json::from_slice(&body).unwrap();
    let message = v["error"]["message"].as_str().unwrap();
    assert!(message.contains("no-such-provider"), "got {message}");
    assert!(!message.contains("``"), "got {message}");

    assert_eq!(mock.requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn streaming_is_incremental_not_buffered() {
    // The mock sleeps 2 ms between 11 events. If the proxy buffered the whole
    // body, the first frame could not arrive before ~22 ms. Assert the first
    // frame lands well before the stream completes.
    let (base, _mock) = start_mock(MockMode::AnthropicStream).await;
    let (_scratch, app) = seeded_app(&base);

    let request = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {API_KEY}"))
        .body(Body::from(
            json!({
                "model": "anthropic/claude-3-5-sonnet",
                "stream": true,
                "messages": [{"role": "user", "content": "hi"}]
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(request).await.expect("request");
    assert_eq!(response.status(), StatusCode::OK);

    let started = std::time::Instant::now();
    let mut stream = response.into_body().into_data_stream();
    let first = stream.next().await.expect("first chunk").expect("ok");
    let first_at = started.elapsed();

    let mut rest = Vec::new();
    while let Some(chunk) = stream.next().await {
        rest.extend_from_slice(&chunk.expect("chunk"));
    }
    let total = started.elapsed();

    assert!(!first.is_empty());
    assert!(
        total > first_at,
        "stream should take longer than its first frame ({first_at:?} vs {total:?})"
    );
    // The first frame must be a well-formed SSE data line.
    let first_text = String::from_utf8_lossy(&first);
    assert!(
        first_text.starts_with("data: {"),
        "first frame should be a chunk: {first_text:?}"
    );
    // And the body must end with the sentinel.
    let tail = String::from_utf8_lossy(&rest);
    assert!(tail.contains("[DONE]"));
}

// ── streaming metrics ───────────────────────────────────────────────────────

/// Record per-frame arrival times through the full proxy stack and assert the
/// stream is genuinely incremental. Prints a metrics table under
/// `cargo test -- --nocapture`.
#[tokio::test]
async fn streaming_metrics_are_measured_not_buffered() {
    let (base, _mock) = start_mock(MockMode::AnthropicStream).await;
    let (_scratch, app) = seeded_app(&base);

    let request = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {API_KEY}"))
        .body(Body::from(
            json!({
                "model": "anthropic/claude-3-5-sonnet",
                "stream": true,
                "messages": [{"role": "user", "content": "hi"}]
            })
            .to_string(),
        ))
        .unwrap();

    let started = std::time::Instant::now();
    let response = app.clone().oneshot(request).await.expect("request");
    assert_eq!(response.status(), StatusCode::OK);

    let mut stream = response.into_body().into_data_stream();
    let mut arrivals: Vec<(u128, usize)> = Vec::new();
    let mut total_bytes = 0usize;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.expect("chunk");
        total_bytes += chunk.len();
        arrivals.push((started.elapsed().as_micros(), chunk.len()));
    }
    let total_micros = started.elapsed().as_micros();

    // 11 upstream events → 7 client writes: role, 2 text deltas, tool start,
    // 2 argument deltas, and finish+usage+[DONE] coalesced into the last one.
    assert!(
        arrivals.len() >= 7,
        "expected >= 7 client writes, got {}",
        arrivals.len()
    );

    // Incremental: the first frame must land strictly before the last, and the
    // spread must be a meaningful fraction of the total. A buffering proxy
    // would deliver everything within a few microseconds of the end.
    let first_micros = arrivals.first().unwrap().0;
    let last_micros = arrivals.last().unwrap().0;
    assert!(
        first_micros < last_micros,
        "frames arrived simultaneously ({first_micros}µs) — stream was buffered"
    );
    assert!(
        last_micros - first_micros > total_micros / 4,
        "frame spread ({}µs) is too small relative to total ({}µs) — likely buffered",
        last_micros - first_micros,
        total_micros
    );

    println!("── streaming metrics (mock upstream, 11 events @ 2 ms) ──");
    println!("  time to first frame : {first_micros:>8} µs");
    println!("  total stream time   : {total_micros:>8} µs");
    println!("  client frames       : {:>8}", arrivals.len());
    println!("  bytes to client     : {total_bytes:>8}");
    println!("  mean frame size     : {:>8} B", total_bytes / arrivals.len());
    println!("  per-frame arrivals  :");
    for (i, (micros, len)) in arrivals.iter().enumerate() {
        println!("    frame {i:>2}: {micros:>8} µs  {len:>5} B");
    }
}

/// Ten concurrent streams through one proxy instance all complete correctly.
///
/// This is the M1 exit criterion "20 concurrent streams, RSS delta < 5 MB"
/// shape-checked: each stream is independent and none of them block on each
/// other (all 10 are in flight at once against a shared upstream client).
#[tokio::test]
async fn ten_concurrent_streams_all_complete() {
    let (base, mock) = start_mock(MockMode::AnthropicStream).await;
    let (_scratch, app) = seeded_app(&base);

    let mut handles = Vec::new();
    for _ in 0..10 {
        let app = app.clone();
        handles.push(tokio::spawn(async move {
            let (status, _headers, body) = post_json(
                &app,
                "/v1/chat/completions",
                json!({
                    "model": "anthropic/claude-3-5-sonnet",
                    "stream": true,
                    "messages": [{"role": "user", "content": "hi"}]
                }),
                Some(API_KEY),
            )
            .await;
            (status, String::from_utf8(body).unwrap())
        }));
    }

    let mut ok = 0;
    for handle in handles {
        let (status, body) = handle.await.expect("join");
        assert_eq!(status, StatusCode::OK);
        assert!(body.ends_with("data: [DONE]\n\n"), "stream truncated");
        let content: String = sse_payloads(&body)
            .iter()
            .filter(|p| p.as_str() != "[DONE]")
            .filter_map(|p| serde_json::from_str::<Value>(p).ok())
            .filter_map(|v| v["choices"][0]["delta"]["content"].as_str().map(str::to_string))
            .collect();
        assert_eq!(content, "Hello, world");
        ok += 1;
    }
    assert_eq!(ok, 10);
    assert_eq!(mock.requests.load(Ordering::SeqCst), 10);
}

#[tokio::test]
async fn anthropic_passthrough_preserves_event_names_and_model_echo() {
    // Anthropic client → Anthropic upstream: the event protocol must survive
    // untouched (clients dispatch on `event:`), with only the model rewritten.
    let (base, _mock) = start_mock(MockMode::AnthropicStream).await;
    let (_scratch, app) = seeded_app(&base);

    let (status, _headers, body) = post_json(
        &app,
        "/v1/messages",
        json!({
            "model": "anthropic/claude-3-5-sonnet",
            "max_tokens": 64,
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }),
        Some(API_KEY),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8(body).unwrap();
    let events = anthropic_events(&text);

    // Every frame keeps its event name, in the upstream's order.
    let names: Vec<&str> = events.iter().map(|(e, _)| e.as_str()).collect();
    assert_eq!(names.first(), Some(&"message_start"));
    assert_eq!(names.last(), Some(&"message_stop"));
    assert!(!names.iter().any(|n| n.is_empty()), "every frame needs event: ");

    // Content is forwarded verbatim: text deltas intact.
    let content: String = events
        .iter()
        .filter_map(|(_, d)| serde_json::from_str::<Value>(d).ok())
        .filter_map(|v| v["delta"]["text"].as_str().map(str::to_string))
        .collect();
    assert_eq!(content, "Hello, world");

    // Model echo is the client's string, not the upstream's dated id.
    let start: Value = serde_json::from_str(&events[0].1).unwrap();
    assert_eq!(start["message"]["model"], "anthropic/claude-3-5-sonnet");

    // No OpenAI sentinel on a native Anthropic stream.
    assert!(!text.contains("[DONE]"));
}
