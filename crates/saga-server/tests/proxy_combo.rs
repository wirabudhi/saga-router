//! Integration tests for Milestone 2:
//! - Multi-account selection and error fallback loop
//! - Model combo resolution and fallback
//! - Model lock behavior and 429 response when all accounts are unavailable

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::State;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

use saga_config::DataDir;
use saga_db::{shared, Db, DbHandle};
use saga_server::settings::SettingsCache;
use saga_server::{build_router, build_state};

struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone)]
struct MockServerState {
    requests: Arc<AtomicUsize>,
}

async fn mock_handler(
    State(state): State<MockServerState>,
    headers: axum::http::HeaderMap,
    body: Body,
) -> Response {
    state.requests.fetch_add(1, Ordering::SeqCst);
    let _ = to_bytes(body, 1 << 20).await;

    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .or_else(|| headers.get("x-api-key").and_then(|v| v.to_str().ok()))
        .unwrap_or_default();

    if auth.contains("sk-acc-1") || auth.contains("sk-openai-fail") {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            axum::Json(json!({
                "error": {
                    "message": "Rate limit exceeded on this account",
                    "type": "rate_limit_error",
                    "code": 429
                }
            })),
        )
            .into_response();
    }

    if auth.contains("sk-bad-request") {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({
                "error": {
                    "message": "context_length_exceeded: maximum context length is 4096 tokens",
                    "type": "invalid_request_error",
                    "code": "context_length_exceeded"
                }
            })),
        )
            .into_response();
    }

    let wants_stream = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.contains("text/event-stream"))
        .unwrap_or(false);

    if wants_stream {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(
                "data: {\"id\":\"chatcmpl-stream\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello from Account 2\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
            ))
            .unwrap();
    }

    if auth.contains("sk-anthropic") {
        return (
            StatusCode::OK,
            axum::Json(json!({
                "id": "msg_mock_anthropic",
                "type": "message",
                "role": "assistant",
                "model": "claude-3-5-sonnet-20241022",
                "content": [{"type": "text", "text": "Hello from Anthropic fallback"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 8, "output_tokens": 6}
            })),
        )
            .into_response();
    }

    // Default: OpenAI success
    (
        StatusCode::OK,
        axum::Json(json!({
            "id": "chatcmpl-mock",
            "object": "chat.completion",
            "created": 1700000000,
            "model": "gpt-4o",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "Hello from Account 2"
                },
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 5,
                "total_tokens": 15
            }
        })),
    )
        .into_response()
}

async fn start_mock_upstream() -> (String, Arc<AtomicUsize>) {
    let requests = Arc::new(AtomicUsize::new(0));
    let state = MockServerState {
        requests: requests.clone(),
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_handler))
        .route("/v1/messages", post(mock_handler))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    (format!("http://{addr}"), requests)
}

fn create_test_app(test_name: &str) -> (Scratch, DbHandle, Router) {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("nr-combo-test-{test_name}-{id}"));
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

    db.execute_batch(
        "INSERT OR REPLACE INTO settings(id, data) VALUES (1, '{\"requireLogin\":false,\"requireApiKey\":false}');",
    )
    .expect("insert settings");

    let settings = SettingsCache::load(&db).expect("load settings");
    let db_handle = shared(db);
    let app = build_router(build_state(db_handle.clone(), settings));
    (Scratch(dir), db_handle, app)
}

async fn post_json(app: &Router, path: &str, body: Value) -> (StatusCode, HeaderMap, Vec<u8>) {
    let req = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-9r-real-ip", "127.0.0.1")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();

    let res = app.clone().oneshot(req).await.expect("execute request");
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, headers, bytes.to_vec())
}

#[tokio::test]
async fn test_multi_account_fallback_succeeds_and_locks_failing_account() {
    let (mock_url, req_count) = start_mock_upstream().await;
    let (_scratch, db, app) = create_test_app("multi_account");

    // Insert 2 accounts for provider "openai":
    // Account 1 (priority 1) has apiKey "sk-acc-1" which fails with 429
    // Account 2 (priority 2) has apiKey "sk-acc-2" which succeeds with 200
    let conn1_data = json!({
        "apiKey": "sk-acc-1",
        "providerSpecificData": { "baseUrl": mock_url }
    })
    .to_string();

    let conn2_data = json!({
        "apiKey": "sk-acc-2",
        "providerSpecificData": { "baseUrl": mock_url }
    })
    .to_string();

    db.execute_batch(&format!(
        "INSERT INTO providerConnections(id, provider, authType, name, priority, isActive, data, createdAt, updatedAt)
         VALUES
         ('conn-1', 'openai', 'apikey', 'Account 1', 1, 1, '{conn1_data}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
         ('conn-2', 'openai', 'apikey', 'Account 2', 2, 1, '{conn2_data}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');"
    ))
    .expect("insert connections");

    let (status, _headers, raw_body) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "openai/gpt-4o",
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&raw_body).unwrap();
    assert_eq!(
        body["choices"][0]["message"]["content"],
        "Hello from Account 2"
    );
    assert_eq!(req_count.load(Ordering::SeqCst), 2);

    // Verify Account 1 now has modelLock_gpt-4o set in DB
    let conn1 = db
        .provider_connection_by_id("conn-1")
        .unwrap()
        .expect("conn-1 exists");
    assert!(
        conn1.get("modelLock_gpt-4o").is_some(),
        "conn-1 should have modelLock_gpt-4o: {conn1:?}"
    );
    assert_eq!(conn1["testStatus"], "unavailable");
    assert_eq!(conn1["errorCode"], 429);
    assert_eq!(conn1["backoffLevel"], 1);

    // Verify Account 2 does NOT have modelLock_gpt-4o
    let conn2 = db
        .provider_connection_by_id("conn-2")
        .unwrap()
        .expect("conn-2 exists");
    assert!(
        conn2.get("modelLock_gpt-4o").is_none(),
        "conn-2 should not be locked"
    );
}

#[tokio::test]
async fn test_multi_account_fallback_streaming() {
    let (mock_url, req_count) = start_mock_upstream().await;
    let (_scratch, db, app) = create_test_app("streaming_fallback");

    let conn1_data = json!({
        "apiKey": "sk-acc-1",
        "providerSpecificData": { "baseUrl": mock_url }
    })
    .to_string();

    let conn2_data = json!({
        "apiKey": "sk-acc-2",
        "providerSpecificData": { "baseUrl": mock_url }
    })
    .to_string();

    db.execute_batch(&format!(
        "INSERT INTO providerConnections(id, provider, authType, name, priority, isActive, data, createdAt, updatedAt)
         VALUES
         ('conn-stream-1', 'openai', 'apikey', 'Account 1', 1, 1, '{conn1_data}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
         ('conn-stream-2', 'openai', 'apikey', 'Account 2', 2, 1, '{conn2_data}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');"
    ))
    .expect("insert connections");

    let (status, headers, raw_body) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "openai/gpt-4o",
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(header::CONTENT_TYPE).unwrap(),
        "text/event-stream"
    );

    let stream_text = String::from_utf8(raw_body).unwrap();
    assert!(stream_text.contains("Hello from Account 2"));
    assert!(stream_text.contains("[DONE]"));
    assert_eq!(req_count.load(Ordering::SeqCst), 2);

    // Verify Account 1 is locked in DB
    let conn1 = db
        .provider_connection_by_id("conn-stream-1")
        .unwrap()
        .expect("conn exists");
    assert!(conn1.get("modelLock_gpt-4o").is_some());
}

#[tokio::test]
async fn test_combo_fallback_across_providers() {
    let (mock_url, req_count) = start_mock_upstream().await;
    let (_scratch, db, app) = create_test_app("combo_fallback");

    // Provider "openai" with failing key
    let openai_data = json!({
        "apiKey": "sk-openai-fail",
        "providerSpecificData": { "baseUrl": mock_url }
    })
    .to_string();

    // Provider "anthropic" with succeeding key
    let anthropic_data = json!({
        "apiKey": "sk-anthropic",
        "providerSpecificData": { "baseUrl": mock_url }
    })
    .to_string();

    db.execute_batch(&format!(
        "INSERT INTO providerConnections(id, provider, authType, name, priority, isActive, data, createdAt, updatedAt)
         VALUES
         ('conn-openai', 'openai', 'apikey', 'OpenAI Conn', 1, 1, '{openai_data}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
         ('conn-anthropic', 'anthropic', 'apikey', 'Anthropic Conn', 1, 1, '{anthropic_data}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
         INSERT INTO combos(id, name, kind, models, createdAt, updatedAt)
         VALUES('combo-1', 'test-combo', 'fallback', '[\"openai/gpt-4o\", \"anthropic/claude-3-5-sonnet\"]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');"
    ))
    .expect("insert connections and combo");

    let (status, _headers, raw_body) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "test-combo",
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&raw_body).unwrap();
    // Anthropic reply was translated to OpenAI ChatCompletion format
    assert_eq!(
        body["choices"][0]["message"]["content"],
        "Hello from Anthropic fallback"
    );
    // Model echoed is the combo name requested
    assert_eq!(body["model"], "test-combo");
    assert_eq!(req_count.load(Ordering::SeqCst), 2);

    // Verify OpenAI connection was locked
    let conn_oa = db
        .provider_connection_by_id("conn-openai")
        .unwrap()
        .expect("conn-openai exists");
    assert!(conn_oa.get("modelLock_gpt-4o").is_some());
}

#[tokio::test]
async fn test_anthropic_dialect_combo_fallback() {
    let (mock_url, req_count) = start_mock_upstream().await;
    let (_scratch, db, app) = create_test_app("anthropic_combo");

    let openai_data = json!({
        "apiKey": "sk-openai-fail",
        "providerSpecificData": { "baseUrl": mock_url }
    })
    .to_string();

    let anthropic_data = json!({
        "apiKey": "sk-anthropic",
        "providerSpecificData": { "baseUrl": mock_url }
    })
    .to_string();

    db.execute_batch(&format!(
        "INSERT INTO providerConnections(id, provider, authType, name, priority, isActive, data, createdAt, updatedAt)
         VALUES
         ('conn-openai', 'openai', 'apikey', 'OpenAI Conn', 1, 1, '{openai_data}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
         ('conn-anthropic', 'anthropic', 'apikey', 'Anthropic Conn', 1, 1, '{anthropic_data}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
         INSERT INTO combos(id, name, kind, models, createdAt, updatedAt)
         VALUES('combo-2', 'claude-combo', 'fallback', '[\"openai/gpt-4o\", \"anthropic/claude-3-5-sonnet\"]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');"
    ))
    .expect("insert connections and combo");

    let (status, _headers, raw_body) = post_json(
        &app,
        "/v1/messages",
        json!({
            "model": "claude-combo",
            "max_tokens": 128,
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&raw_body).unwrap();
    assert_eq!(body["type"], "message");
    assert_eq!(body["model"], "claude-combo");
    assert_eq!(
        body["content"][0]["text"],
        "Hello from Anthropic fallback"
    );
    assert_eq!(req_count.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn test_all_accounts_locked_returns_429() {
    let (mock_url, req_count) = start_mock_upstream().await;
    let (_scratch, db, app) = create_test_app("all_locked");

    // Two accounts for provider "openai", both already modelLocked into 2035
    let conn1_data = json!({
        "apiKey": "sk-acc-1",
        "modelLock_gpt-4o": "2035-01-01T00:00:00.000Z",
        "providerSpecificData": { "baseUrl": mock_url }
    })
    .to_string();

    let conn2_data = json!({
        "apiKey": "sk-acc-2",
        "modelLock_gpt-4o": "2035-01-01T00:00:00.000Z",
        "providerSpecificData": { "baseUrl": mock_url }
    })
    .to_string();

    db.execute_batch(&format!(
        "INSERT INTO providerConnections(id, provider, authType, name, priority, isActive, data, createdAt, updatedAt)
         VALUES
         ('conn-1', 'openai', 'apikey', 'Account 1', 1, 1, '{conn1_data}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
         ('conn-2', 'openai', 'apikey', 'Account 2', 2, 1, '{conn2_data}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');"
    ))
    .expect("insert connections");

    let (status, _headers, raw_body) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "openai/gpt-4o",
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;

    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let body: Value = serde_json::from_slice(&raw_body).unwrap();
    assert_eq!(body["error"]["type"], "rate_limit_error");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("All accounts unavailable or locked for gpt-4o"),
        "error message should indicate all accounts are locked: {body:?}"
    );

    // Mock upstream should not have been called because accounts were locked before selection
    assert_eq!(req_count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn test_non_fallbackable_error_does_not_lock_account() {
    let (mock_url, req_count) = start_mock_upstream().await;
    let (_scratch, db, app) = create_test_app("client_error");

    let conn_data = json!({
        "apiKey": "sk-bad-request",
        "providerSpecificData": { "baseUrl": mock_url }
    })
    .to_string();

    db.execute_batch(&format!(
        "INSERT INTO providerConnections(id, provider, authType, name, priority, isActive, data, createdAt, updatedAt)
         VALUES
         ('conn-bad', 'openai', 'apikey', 'Bad Account', 1, 1, '{conn_data}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');"
    ))
    .expect("insert connection");

    let (status, _headers, raw_body) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "openai/gpt-4o",
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&raw_body).unwrap();
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("context_length_exceeded"));
    assert_eq!(req_count.load(Ordering::SeqCst), 1);

    // Verify account was NOT locked
    let conn = db
        .provider_connection_by_id("conn-bad")
        .unwrap()
        .expect("conn exists");
    assert!(
        conn.get("modelLock_gpt-4o").is_none(),
        "client 400 error should not lock the account"
    );
}

#[tokio::test]
async fn test_combo_all_candidates_fail_returns_429() {
    let (mock_url, _req_count) = start_mock_upstream().await;
    let (_scratch, db, app) = create_test_app("combo_all_fail");

    // Both accounts return 429
    let conn1_data = json!({
        "apiKey": "sk-acc-1",
        "providerSpecificData": { "baseUrl": mock_url }
    })
    .to_string();

    let conn2_data = json!({
        "apiKey": "sk-openai-fail",
        "providerSpecificData": { "baseUrl": mock_url }
    })
    .to_string();

    db.execute_batch(&format!(
        "INSERT INTO providerConnections(id, provider, authType, name, priority, isActive, data, createdAt, updatedAt)
         VALUES
         ('conn-oa1', 'openai', 'apikey', 'OA 1', 1, 1, '{conn1_data}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
         ('conn-oa2', 'openai', 'apikey', 'OA 2', 2, 1, '{conn2_data}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
         INSERT INTO combos(id, name, kind, models, createdAt, updatedAt)
         VALUES('combo-fail', 'failing-combo', 'fallback', '[\"openai/gpt-4o\"]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');"
    ))
    .expect("insert connections and combo");

    let (status, _headers, raw_body) = post_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "failing-combo",
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;

    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let body: Value = serde_json::from_slice(&raw_body).unwrap();
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("All candidate models failed for combo `failing-combo`"));
}
