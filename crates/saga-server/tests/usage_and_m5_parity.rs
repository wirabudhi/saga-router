//! Integration tests for Milestone 5:
//! - Usage tracking and `/api/usage/stats`, `/api/usage/history`
//! - Model availability and lock inspection (`/api/models/availability`)
//! - Model alias CRUD (`/api/models/alias`)
//! - Proxy pools CRUD (`/api/proxy-pools`)
//! - Database export/import (`/api/settings/database`)
//! - Gemini wire translation round-trip

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::State;
use axum::http::{header, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use serde_json::{json, Map, Value};
use tower::ServiceExt;

use saga_config::DataDir;
use saga_core::wire::openai::{ChatMessage, ChatCompletionRequest, MessageContent};
use saga_core::{gemini_response_to_openai, openai_request_to_gemini};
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
    _headers: axum::http::HeaderMap,
    body: Body,
) -> Response {
    state.requests.fetch_add(1, Ordering::SeqCst);
    let _ = to_bytes(body, 1 << 20).await;

    (
        StatusCode::OK,
        axum::Json(json!({
            "id": "chatcmpl-mock-m5",
            "object": "chat.completion",
            "created": 1700000000,
            "model": "gpt-4o",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "Hello from M5 mock upstream"
                },
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 12,
                "completion_tokens": 8,
                "total_tokens": 20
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
    let dir = std::env::temp_dir().join(format!("nr-m5-test-{test_name}-{id}"));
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

async fn send_req(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-9r-real-ip", "127.0.0.1");

    let req = match body {
        Some(b) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&b).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };

    let res = app.clone().oneshot(req).await.expect("request");
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 4 * 1024 * 1024)
        .await
        .expect("body bytes");
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn test_proxy_usage_recording_and_stats() {
    let (_scratch, db_handle, app) = create_test_app("usage-stats");
    let (mock_url, _req_count) = start_mock_upstream().await;

    // Initially, usage stats should be 0
    let (st, stats) = send_req(&app, Method::GET, "/api/usage/stats", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(stats["totalRequests"], json!(0));
    assert_eq!(stats["totalPromptTokens"], json!(0));
    assert_eq!(stats["totalCompletionTokens"], json!(0));

    // Register active provider connection pointing to mock upstream
    let mut conn = Map::new();
    conn.insert("provider".into(), json!("openai"));
    conn.insert("authType".into(), json!("apikey"));
    conn.insert("name".into(), json!("Mock OpenAI"));
    conn.insert("apiKey".into(), json!("sk-test-proxy"));
    conn.insert(
        "providerSpecificData".into(),
        json!({ "baseUrl": mock_url }),
    );
    conn.insert("isActive".into(), json!(true));
    let _ = db_handle.create_provider_connection(&conn).unwrap();

    // Send a non-streaming chat completion request
    let chat_body = json!({
        "model": "openai/gpt-4o",
        "messages": [
            { "role": "user", "content": "Hello usage tracking" }
        ]
    });
    let (chat_st, chat_res) = send_req(
        &app,
        Method::POST,
        "/v1/chat/completions",
        Some(chat_body),
    )
    .await;
    assert_eq!(chat_st, StatusCode::OK);
    assert_eq!(chat_res["choices"][0]["message"]["content"], "Hello from M5 mock upstream");

    // Check /api/usage/stats
    let (st2, stats2) = send_req(&app, Method::GET, "/api/usage/stats", None).await;
    assert_eq!(st2, StatusCode::OK);
    assert_eq!(stats2["totalRequests"], json!(1));
    assert_eq!(stats2["totalPromptTokens"], json!(12));
    assert_eq!(stats2["totalCompletionTokens"], json!(8));
    assert_eq!(stats2["byProvider"]["openai"]["requests"], json!(1));
    assert_eq!(stats2["byProvider"]["openai"]["promptTokens"], json!(12));
    assert_eq!(stats2["byProvider"]["openai"]["completionTokens"], json!(8));

    // Check /api/usage/history
    let (st3, hist) = send_req(&app, Method::GET, "/api/usage/history?limit=10&offset=0", None).await;
    assert_eq!(st3, StatusCode::OK);
    let history_items = hist["history"].as_array().expect("history array");
    assert_eq!(history_items.len(), 1);
    assert_eq!(history_items[0]["provider"], json!("openai"));
    assert_eq!(history_items[0]["model"], json!("gpt-4o"));
    assert_eq!(history_items[0]["promptTokens"], json!(12));
    assert_eq!(history_items[0]["completionTokens"], json!(8));
    assert_eq!(history_items[0]["status"], json!(200));
}

#[tokio::test]
async fn test_models_availability_locks() {
    let (_scratch, db_handle, app) = create_test_app("models-availability");

    // Add connection with future (active) lock
    let mut conn1 = Map::new();
    conn1.insert("provider".into(), json!("openai"));
    conn1.insert("authType".into(), json!("apikey"));
    conn1.insert("name".into(), json!("Conn Locked"));
    conn1.insert("modelLock_gpt-4o".into(), json!("2035-01-01T00:00:00.000Z"));
    conn1.insert("lastError".into(), json!("Rate limit exceeded"));
    conn1.insert("isActive".into(), json!(true));
    let _ = db_handle.create_provider_connection(&conn1).unwrap();

    // Add connection with past (expired) lock
    let mut conn2 = Map::new();
    conn2.insert("provider".into(), json!("anthropic"));
    conn2.insert("authType".into(), json!("apikey"));
    conn2.insert("name".into(), json!("Conn Expired"));
    conn2.insert("modelLock_claude-3-5-sonnet".into(), json!("2020-01-01T00:00:00.000Z"));
    conn2.insert("isActive".into(), json!(true));
    let _ = db_handle.create_provider_connection(&conn2).unwrap();

    // Query /api/models/availability
    let (st, res) = send_req(&app, Method::GET, "/api/models/availability", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(res["unavailableCount"].as_u64().unwrap() >= 1);

    let models = res["models"].as_array().expect("models array");
    let locked = models
        .iter()
        .find(|m| m["model"] == "gpt-4o")
        .expect("gpt-4o in models list");
    assert_eq!(locked["status"], json!("unavailable"));
    assert_eq!(locked["provider"], json!("openai"));

    let unlocked = models
        .iter()
        .find(|m| m["model"] == "claude-3-5-sonnet")
        .expect("claude-3-5-sonnet in models list");
    assert_eq!(unlocked["status"], json!("available"));
    assert_eq!(unlocked["provider"], json!("anthropic"));

    // Availability map checks
    assert_eq!(res["availability"]["gpt-4o"]["status"], json!("unavailable"));
    assert_eq!(res["availability"]["gpt-4o"]["available"], json!(false));
    assert_eq!(res["availability"]["claude-3-5-sonnet"]["status"], json!("available"));
    assert_eq!(res["availability"]["claude-3-5-sonnet"]["available"], json!(true));
}

#[tokio::test]
async fn test_models_alias_crud() {
    let (_scratch, _db_handle, app) = create_test_app("alias-crud");

    // 1. Initial list should be empty
    let (st1, res1) = send_req(&app, Method::GET, "/api/models/alias", None).await;
    assert_eq!(st1, StatusCode::OK);
    assert!(res1["aliases"].as_object().unwrap().is_empty());

    // 2. PUT alias
    let put_body = json!({
        "alias": "fast",
        "model": "openai/gpt-4o-mini"
    });
    let (st2, res2) = send_req(&app, Method::PUT, "/api/models/alias", Some(put_body)).await;
    assert_eq!(st2, StatusCode::OK);
    assert_eq!(res2["success"], json!(true));
    assert_eq!(res2["alias"], json!("fast"));
    assert_eq!(res2["model"], json!("openai/gpt-4o-mini"));

    // 3. GET alias list
    let (st3, res3) = send_req(&app, Method::GET, "/api/models/alias", None).await;
    assert_eq!(st3, StatusCode::OK);
    assert_eq!(res3["aliases"]["fast"], json!("openai/gpt-4o-mini"));

    // 4. DELETE by path: /api/models/alias/fast
    let (st4, res4) = send_req(&app, Method::DELETE, "/api/models/alias/fast", None).await;
    assert_eq!(st4, StatusCode::OK);
    assert_eq!(res4["success"], json!(true));

    // Confirm deleted
    let (st5, res5) = send_req(&app, Method::GET, "/api/models/alias", None).await;
    assert_eq!(st5, StatusCode::OK);
    assert!(res5["aliases"].get("fast").is_none());

    // 5. Test DELETE via query string: /api/models/alias?alias=smart
    let put_body2 = json!({
        "alias": "smart",
        "target": "anthropic/claude-3-5-sonnet"
    });
    let (st6, _) = send_req(&app, Method::PUT, "/api/models/alias", Some(put_body2)).await;
    assert_eq!(st6, StatusCode::OK);

    let (st7, res7) = send_req(&app, Method::DELETE, "/api/models/alias?alias=smart", None).await;
    assert_eq!(st7, StatusCode::OK);
    assert_eq!(res7["success"], json!(true));

    let (_, res8) = send_req(&app, Method::GET, "/api/models/alias", None).await;
    assert!(res8["aliases"].get("smart").is_none());
}

#[tokio::test]
async fn test_proxy_pools_crud() {
    let (_scratch, _db_handle, app) = create_test_app("proxy-pools-crud");

    // 1. Initial list should be empty
    let (st1, res1) = send_req(&app, Method::GET, "/api/proxy-pools", None).await;
    assert_eq!(st1, StatusCode::OK);
    assert_eq!(res1["proxyPools"].as_array().unwrap().len(), 0);

    // 2. POST create proxy pool
    let create_body = json!({
        "name": "US Residential Pool",
        "proxyUrl": "socks5://10.0.0.1:1080",
        "isActive": true,
        "type": "residential"
    });
    let (st2, res2) = send_req(&app, Method::POST, "/api/proxy-pools", Some(create_body)).await;
    assert_eq!(st2, StatusCode::CREATED);
    let pool_id = res2["proxyPool"]["id"].as_str().expect("id str").to_string();
    assert_eq!(res2["proxyPool"]["name"], json!("US Residential Pool"));
    assert_eq!(res2["proxyPool"]["isActive"], json!(true));

    // 3. GET /api/proxy-pools/{id}
    let (st3, res3) = send_req(
        &app,
        Method::GET,
        &format!("/api/proxy-pools/{pool_id}"),
        None,
    )
    .await;
    assert_eq!(st3, StatusCode::OK);
    assert_eq!(res3["proxyPool"]["id"], json!(pool_id));
    assert_eq!(res3["proxyPool"]["name"], json!("US Residential Pool"));

    // 4. PUT /api/proxy-pools/{id}
    let update_body = json!({
        "name": "US Residential Pool Updated",
        "testStatus": "active"
    });
    let (st4, res4) = send_req(
        &app,
        Method::PUT,
        &format!("/api/proxy-pools/{pool_id}"),
        Some(update_body),
    )
    .await;
    assert_eq!(st4, StatusCode::OK);
    assert_eq!(res4["proxyPool"]["name"], json!("US Residential Pool Updated"));
    assert_eq!(res4["proxyPool"]["testStatus"], json!("active"));

    // 5. Query with filter ?isActive=true
    let (st5, res5) = send_req(&app, Method::GET, "/api/proxy-pools?isActive=true", None).await;
    assert_eq!(st5, StatusCode::OK);
    assert_eq!(res5["proxyPools"].as_array().unwrap().len(), 1);

    // 6. DELETE /api/proxy-pools/{id}
    let (st6, res6) = send_req(
        &app,
        Method::DELETE,
        &format!("/api/proxy-pools/{pool_id}"),
        None,
    )
    .await;
    assert_eq!(st6, StatusCode::OK);
    assert_eq!(res6["success"], json!(true));

    // 7. Verify 404 after deletion
    let (st7, _) = send_req(
        &app,
        Method::GET,
        &format!("/api/proxy-pools/{pool_id}"),
        None,
    )
    .await;
    assert_eq!(st7, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_provider_nodes_crud() {
    let (_scratch, _db_handle, app) = create_test_app("provider-nodes-crud");

    // 1. Initial list should be empty
    let (st1, res1) = send_req(&app, Method::GET, "/api/provider-nodes", None).await;
    assert_eq!(st1, StatusCode::OK);
    assert_eq!(res1["nodes"].as_array().unwrap().len(), 0);

    // 2. POST create provider node
    let create_body = json!({
        "name": "Local Ollama Node",
        "prefix": "ollama",
        "baseUrl": "http://localhost:11434",
        "type": "openai-compatible",
        "apiType": "openai"
    });
    let (st2, res2) = send_req(&app, Method::POST, "/api/provider-nodes", Some(create_body)).await;
    assert_eq!(st2, StatusCode::CREATED);
    assert_eq!(res2["ok"], json!(true));
    let node_id = res2["node"]["id"].as_str().expect("id str").to_string();
    assert_eq!(res2["node"]["name"], json!("Local Ollama Node"));
    assert_eq!(res2["node"]["prefix"], json!("ollama"));
    assert_eq!(res2["node"]["baseUrl"], json!("http://localhost:11434"));
    assert_eq!(res2["node"]["type"], json!("openai-compatible"));
    assert_eq!(res2["node"]["apiType"], json!("openai"));

    // 3. GET /api/provider-nodes
    let (st3, res3) = send_req(&app, Method::GET, "/api/provider-nodes", None).await;
    assert_eq!(st3, StatusCode::OK);
    let nodes = res3["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["id"], json!(node_id));

    // 4. DELETE /api/provider-nodes/{id}
    let (st4, res4) = send_req(
        &app,
        Method::DELETE,
        &format!("/api/provider-nodes/{node_id}"),
        None,
    )
    .await;
    assert_eq!(st4, StatusCode::OK);
    assert_eq!(res4["success"], json!(true));

    // 5. Verify empty list after deletion
    let (st5, res5) = send_req(&app, Method::GET, "/api/provider-nodes", None).await;
    assert_eq!(st5, StatusCode::OK);
    assert_eq!(res5["nodes"].as_array().unwrap().len(), 0);

    // 6. DELETE again returns 404
    let (st6, _) = send_req(
        &app,
        Method::DELETE,
        &format!("/api/provider-nodes/{node_id}"),
        None,
    )
    .await;
    assert_eq!(st6, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_database_export_import_api() {
    let (_scratch1, db_src, app_src) = create_test_app("db-export-src");

    // Populate source database
    db_src.set_model_alias("alias-src", "target-src").unwrap();
    let _ = db_src.create_api_key(Some("Export Key"), "sk-export-key-999", None).unwrap();
    let _ = db_src.create_proxy_pool(&json!({
        "name": "Pool Exported",
        "proxyUrl": "http://10.10.10.10:8080",
        "isActive": true
    })).unwrap();

    // Export via GET /api/settings/database
    let (st_exp, dump) = send_req(&app_src, Method::GET, "/api/settings/database", None).await;
    assert_eq!(st_exp, StatusCode::OK);
    assert!(dump.get("apiKeys").is_some());
    assert!(dump.get("proxyPools").is_some());
    assert!(dump.get("kv").is_some());

    // Create destination app/database
    let (_scratch2, db_dst, app_dst) = create_test_app("db-import-dst");

    // Verify destination doesn't have the data yet
    assert_eq!(db_dst.model_aliases().unwrap().get("alias-src"), None);
    assert!(!db_dst.validate_api_key("sk-export-key-999").unwrap());

    // Import via POST /api/settings/database
    let (st_imp, res_imp) = send_req(
        &app_dst,
        Method::POST,
        "/api/settings/database",
        Some(dump),
    )
    .await;
    assert_eq!(st_imp, StatusCode::OK);
    assert_eq!(res_imp["success"], json!(true));

    // Verify restored data in destination
    let aliases = db_dst.model_aliases().unwrap();
    assert_eq!(aliases.get("alias-src"), Some(&json!("target-src")));
    assert!(db_dst.validate_api_key("sk-export-key-999").unwrap());

    let pools = db_dst.proxy_pools().unwrap();
    assert_eq!(pools.len(), 1);
    assert_eq!(pools[0]["name"], json!("Pool Exported"));
}

#[test]
fn test_gemini_wire_translation_roundtrip() {
    let req = ChatCompletionRequest {
        model: "gemini-1.5-flash".into(),
        messages: vec![
            ChatMessage {
                role: "system".into(),
                content: Some(MessageContent::Text("Translate to French".into())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                extra: Map::new(),
            },
            ChatMessage {
                role: "user".into(),
                content: Some(MessageContent::Text("Good morning!".into())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                extra: Map::new(),
            },
        ],
        max_tokens: Some(256),
        max_completion_tokens: None,
        temperature: Some(0.2),
        top_p: Some(0.9),
        n: None,
        stream: None,
        stream_options: None,
        stop: None,
        tools: None,
        tool_choice: None,
        parallel_tool_calls: None,
        presence_penalty: None,
        frequency_penalty: None,
        user: None,
        response_format: None,
        seed: None,
        extra: Map::new(),
    };

    let gemini_req = openai_request_to_gemini(&req).expect("convert request to gemini");
    assert_eq!(
        gemini_req["systemInstruction"]["parts"][0]["text"],
        "Translate to French"
    );
    assert_eq!(gemini_req["contents"][0]["role"], "user");
    assert_eq!(gemini_req["contents"][0]["parts"][0]["text"], "Good morning!");
    let temp = gemini_req["generationConfig"]["temperature"].as_f64().unwrap();
    assert!((temp - 0.2).abs() < 1e-5);
    assert_eq!(gemini_req["generationConfig"]["maxOutputTokens"], 256);

    let gemini_resp = json!({
        "candidates": [
            {
                "content": {
                    "parts": [
                        { "text": "Bonjour !" }
                    ],
                    "role": "model"
                },
                "finishReason": "STOP",
                "index": 0
            }
        ],
        "usageMetadata": {
            "promptTokenCount": 8,
            "candidatesTokenCount": 3,
            "totalTokenCount": 11
        }
    });

    let openai_resp = gemini_response_to_openai(&gemini_resp, "google/gemini-1.5-flash")
        .expect("convert response to openai");
    assert_eq!(openai_resp["object"], "chat.completion");
    assert_eq!(openai_resp["model"], "google/gemini-1.5-flash");
    assert_eq!(openai_resp["choices"][0]["message"]["role"], "assistant");
    assert_eq!(openai_resp["choices"][0]["message"]["content"], "Bonjour !");
    assert_eq!(openai_resp["choices"][0]["finish_reason"], "stop");
    assert_eq!(openai_resp["usage"]["prompt_tokens"], 8);
    assert_eq!(openai_resp["usage"]["completion_tokens"], 3);
    assert_eq!(openai_resp["usage"]["total_tokens"], 11);
}
