//! CodeBuddy quirks end to end against a mock gateway:
//! request shaping + headers, forced streaming folded back to JSON,
//! CN stream normalization, and 6004 frequency limits cooling the account
//! down until the reset time.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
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

#[derive(Clone, Default)]
struct Seen {
    calls: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
}

/// `sk-limited` answers a 6004 with a far-future reset; everything else streams
/// a reply whose only choice never sends a finish_reason (CN quirk).
async fn gateway(State(seen): State<Seen>, headers: HeaderMap, body: Body) -> Response {
    let bytes = to_bytes(body, 1 << 20).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    seen.calls.lock().unwrap().push((headers.clone(), body));

    let auth = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
    if auth.contains("sk-limited") {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"code": 6004, "msg": "超出频率限制, 2099-01-01 00:00:00 重置"})),
        )
            .into_response();
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(concat!(
            "data: {\"id\":\"cb-1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"glm-5.2\",",
            "\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Halo dari CodeBuddy\"},\"finish_reason\":\"\"}]}\n\n",
            "data: {\"id\":\"cb-1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"glm-5.2\",\"choices\":[],",
            "\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":3,\"total_tokens\":7}}\n\n",
            "data: [DONE]\n\n",
        )))
        .unwrap()
}

async fn start_gateway() -> (String, Seen) {
    let seen = Seen::default();
    let app = Router::new()
        .route("/v2/chat/completions", post(gateway))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    (format!("http://{addr}"), seen)
}

fn app(name: &str) -> (Scratch, DbHandle, Router) {
    let dir = std::env::temp_dir().join(format!("saga-codebuddy-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let data_dir = DataDir {
        path: dir.clone(),
        db_dir: dir.join("db"),
        data_file: dir.join("db").join("data.sqlite"),
        from_env: true,
    };
    let db = Db::open_or_create(&data_dir).unwrap();
    db.ensure_schema().unwrap();
    db.execute_batch(
        "INSERT OR REPLACE INTO settings(id, data) VALUES (1, '{\"requireLogin\":false,\"requireApiKey\":false}');",
    )
    .unwrap();
    let settings = SettingsCache::load(&db).unwrap();
    let db = shared(db);
    let router = build_router(build_state(db.clone(), settings));
    (Scratch(dir), db, router)
}

fn add_conn(db: &DbHandle, id: &str, provider: &str, key: &str, priority: i64, base: &str) {
    let data = json!({"apiKey": key, "providerSpecificData": {"baseUrl": base}}).to_string();
    db.execute_batch(&format!(
        "INSERT INTO providerConnections(id, provider, authType, name, priority, isActive, data, createdAt, updatedAt)
         VALUES ('{id}', '{provider}', 'apikey', '{id}', {priority}, 1, '{data}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');"
    ))
    .unwrap();
}

async fn chat(app: &Router, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn intl_shapes_request_sends_ide_headers_and_folds_stream_to_json() {
    let (base, seen) = start_gateway().await;
    let (_s, db, app) = app("intl");
    add_conn(&db, "cb-intl", "codebuddy-intl", "sk-ok", 1, &base);

    let (status, body) = chat(
        &app,
        json!({
            "model": "codebuddy-intl/glm-5.2",
            "stream": false,
            "reasoning_effort": "high",
            "messages": [
                {"role": "system", "content": "Be brief."},
                {"role": "user", "content": "halo"}
            ]
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["choices"][0]["message"]["content"], "Halo dari CodeBuddy");

    let calls = seen.calls.lock().unwrap();
    let (headers, sent) = &calls[0];
    assert_eq!(headers["x-ide-type"], "IDE");
    assert_eq!(headers["user-agent"], "IDE/2.108.1 CodeBuddy/2.108.1");
    let request_id = headers["x-request-id"].to_str().unwrap();
    assert!(!request_id.is_empty());
    assert_eq!(headers["x-conversation-request-id"], request_id);
    assert!(headers.contains_key("x-conversation-id"));

    assert_eq!(sent["stream"], true, "CodeBuddy only accepts streaming");
    assert_eq!(sent["reasoning_summary"], "auto");
    assert_eq!(sent["messages"][0], json!({"role": "system", "content": "Be brief."}));
    assert_eq!(sent["messages"][1]["content"], json!([{"type": "text", "text": "halo"}]));
}

#[tokio::test]
async fn cn_stream_gets_a_terminal_finish_reason() {
    let (base, seen) = start_gateway().await;
    let (_s, db, app) = app("cn");
    add_conn(&db, "cb-cn", "codebuddy-cn", "sk-ok", 1, &base);

    let (status, body) = chat(
        &app,
        json!({"model": "cbcn/glm-5.2", "messages": [{"role": "user", "content": "halo"}]}),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["choices"][0]["message"]["content"], "Halo dari CodeBuddy");
    assert_eq!(body["choices"][0]["finish_reason"], "stop");

    let calls = seen.calls.lock().unwrap();
    let (headers, sent) = &calls[0];
    assert_eq!(headers["x-ide-type"], "CLI");
    // CN keeps the plain OpenAI message shape.
    assert_eq!(sent["messages"][0], json!({"role": "user", "content": "halo"}));
}

#[tokio::test]
async fn frequency_limit_cools_account_until_capped_reset_and_falls_back() {
    let (base, seen) = start_gateway().await;
    let (_s, db, app) = app("limit");
    add_conn(&db, "cb-limited", "codebuddy-cn", "sk-limited", 1, &base);
    add_conn(&db, "cb-ok", "codebuddy-cn", "sk-ok", 2, &base);

    let (status, body) = chat(
        &app,
        json!({"model": "cbcn/glm-5.2", "messages": [{"role": "user", "content": "halo"}]}),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(seen.calls.lock().unwrap().len(), 2, "fell back to the second account");

    let limited = db.provider_connection_by_id("cb-limited").unwrap().unwrap();
    assert_eq!(limited["errorCode"], 429, "6004 is reclassified as a rate limit");
    assert_eq!(limited["backoffLevel"], 0, "exact reset, not exponential backoff");
    let lock = limited["modelLock_glm-5.2"].as_str().expect("model lock set");
    let lock_ms = saga_core::routing::error_rules::parse_iso_to_epoch_ms(lock).unwrap();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let cooldown = lock_ms - now_ms;
    // Reset is in 2099, so the cooldown is capped at 30 minutes.
    assert!(cooldown > 29 * 60_000 && cooldown <= 30 * 60_000, "cooldown {cooldown}ms");
}
