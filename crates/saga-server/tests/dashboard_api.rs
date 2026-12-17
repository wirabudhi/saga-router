//! Integration tests for Milestone 4: Dashboard API CRUD and UI serving.

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

use saga_config::DataDir;
use saga_db::{shared, Db};
use saga_server::settings::SettingsCache;
use saga_server::{build_router, build_router_with_assets, build_state};

struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture_dir() -> Scratch {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("nr-dashboard-{}-{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    Scratch(dir)
}

fn seeded_db() -> (Scratch, Db) {
    let scratch = fixture_dir();
    let data_dir = DataDir {
        path: scratch.0.clone(),
        db_dir: scratch.0.join("db"),
        data_file: scratch.0.join("db").join("data.sqlite"),
        from_env: true,
    };

    let db = Db::open_or_create(&data_dir).expect("open fixture db");
    db.ensure_schema().expect("schema");

    let seed = include_str!("../../../fixtures/seed.sql");
    db.execute_batch(seed).expect("seed fixture");
    (scratch, db)
}

fn app_router(db: Db) -> axum::Router {
    let settings = SettingsCache::load(&db).expect("settings cache");
    build_router(build_state(shared(db), settings))
}

async fn req_json(
    app: &axum::Router,
    method: Method,
    path: &str,
    body: Option<Value>,
    cookie: Option<&str>,
) -> (StatusCode, Value, axum::http::HeaderMap) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("x-9r-real-ip", "127.0.0.1");

    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }

    let req = match body {
        Some(b) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&b).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };

    let res = app.clone().oneshot(req).await.expect("request");
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = to_bytes(res.into_body(), 4 * 1024 * 1024)
        .await
        .expect("body bytes");
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val, headers)
}

// ── 1. Auth: login, status, logout ─────────────────────────────────────────

#[tokio::test]
async fn test_auth_login_status_logout() {
    let (_scratch, db) = seeded_db();
    db.execute_batch(
        "UPDATE settings SET data = json_set(data, '$.password', 's3cret-pass', '$.requireLogin', json('true')) WHERE id = 1;",
    )
    .expect("set password");
    let app = app_router(db);

    // requireLogin on and no session: unauthenticated.
    let (status, body, _) = req_json(&app, Method::GET, "/api/auth/status", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["authenticated"], json!(false));
    assert_eq!(body["requireLogin"], json!(true));

    // Wrong password and the old built-in default are both rejected.
    for bad in ["wrong-password", "123456", ""] {
        let (status, body, _) = req_json(
            &app,
            Method::POST,
            "/api/auth/login",
            Some(json!({ "password": bad })),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "password {bad:?} must fail");
        assert!(body.get("error").is_some());
    }

    // A forged cookie is not a session.
    let (_, body, _) = req_json(
        &app,
        Method::GET,
        "/api/auth/status",
        None,
        Some("auth_token=authenticated"),
    )
    .await;
    assert_eq!(body["authenticated"], json!(false));

    // Correct password issues a random, HttpOnly session token.
    let (status, body, headers) = req_json(
        &app,
        Method::POST,
        "/api/auth/login",
        Some(json!({ "password": "s3cret-pass" })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], json!(true));
    let set_cookie = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("set-cookie present")
        .to_string();
    assert!(set_cookie.contains("HttpOnly"));
    let session = set_cookie
        .split(';')
        .next()
        .unwrap()
        .to_string(); // "auth_token=<token>"
    let token = session.trim_start_matches("auth_token=");
    assert_eq!(token.len(), 64, "256-bit hex token");
    assert_ne!(token, "authenticated");

    let (_, body, _) =
        req_json(&app, Method::GET, "/api/auth/status", None, Some(&session)).await;
    assert_eq!(body["authenticated"], json!(true));

    // Logout clears the cookie and revokes the session server-side.
    let (status, body, headers) =
        req_json(&app, Method::POST, "/api/auth/logout", None, Some(&session)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], json!(true));
    let logout_cookie = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("set-cookie present");
    assert!(logout_cookie.contains("Max-Age=0") || logout_cookie.contains("auth_token=;"));

    let (_, body, _) =
        req_json(&app, Method::GET, "/api/auth/status", None, Some(&session)).await;
    assert_eq!(body["authenticated"], json!(false), "revoked token is dead");
}

#[tokio::test]
async fn test_client_supplied_peer_headers_are_replaced_by_socket_address() {
    let (_scratch, db) = seeded_db();
    db.execute_batch(
        "UPDATE settings SET data = json_set(data, '$.requireLogin', json('true')) WHERE id = 1;",
    )
    .expect("require login");
    let app = app_router(db);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });

    // The real peer is loopback. If the spoofed header survived, the gate
    // would see a remote client and refuse; the stamped socket address wins.
    let client = reqwest::Client::new();
    let res = client
        .get(format!("http://{addr}/api/providers"))
        .header("x-9r-real-ip", "203.0.113.9")
        .header("x-9r-via-proxy", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "loopback socket is local despite spoofed headers");
}

// ── 2. Provider CRUD ───────────────────────────────────────────────────────

#[tokio::test]
async fn test_provider_crud() {
    let (_scratch, db) = seeded_db();
    let app = app_router(db);

    // List initial providers
    let (status, body, _) = req_json(&app, Method::GET, "/api/providers", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let initial_count = body["connections"].as_array().unwrap().len();

    // Create provider
    let new_provider = json!({
        "provider": "anthropic",
        "authType": "apikey",
        "name": "Integration Anthropic",
        "apiKey": "sk-ant-secret-key-123",
        "priority": 12,
        "isActive": true
    });
    let (status, body, _) = req_json(
        &app,
        Method::POST,
        "/api/providers",
        Some(new_provider),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let created = &body["connection"];
    let id = created["id"].as_str().expect("id is string").to_string();
    assert_eq!(created["name"], json!("Integration Anthropic"));
    assert_eq!(created["provider"], json!("anthropic"));
    assert_eq!(created["priority"], json!(12));
    assert_eq!(created["isActive"], json!(true));
    // Verify apiKey secret is stripped from response
    assert!(created.get("apiKey").is_none());

    // Get provider by id
    let (status, body, _) = req_json(
        &app,
        Method::GET,
        &format!("/api/providers/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["connection"]["id"], json!(id));

    // List providers has +1
    let (status, body, _) = req_json(&app, Method::GET, "/api/providers", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["connections"].as_array().unwrap().len(), initial_count + 1);

    // Update provider
    let updates = json!({
        "name": "Renamed Anthropic",
        "priority": 3,
        "isActive": false
    });
    let (status, body, _) = req_json(
        &app,
        Method::PUT,
        &format!("/api/providers/{id}"),
        Some(updates),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["connection"]["name"], json!("Renamed Anthropic"));
    assert_eq!(body["connection"]["priority"], json!(3));
    assert_eq!(body["connection"]["isActive"], json!(false));

    // Delete provider
    let (status, body, _) = req_json(
        &app,
        Method::DELETE,
        &format!("/api/providers/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["message"], json!("Connection deleted successfully"));

    // Get after delete returns 404
    let (status, _, _) = req_json(
        &app,
        Method::GET,
        &format!("/api/providers/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Delete again returns 404
    let (status, _, _) = req_json(
        &app,
        Method::DELETE,
        &format!("/api/providers/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_providers_catalog_and_connection_test() {
    let (_scratch, db) = seeded_db();
    let app = app_router(db);

    // 1. GET /api/providers/catalog
    let (status, body, headers) = req_json(&app, Method::GET, "/api/providers/catalog", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()), Some("application/json"));
    let catalog = body.as_array().expect("providers catalog array");
    assert_eq!(catalog.len(), 146);
    assert!(catalog.iter().any(|p| p["id"] == json!("openai")));

    // 2. POST /api/providers/{id}/test - connection not found -> 404
    let (status, body, _) = req_json(
        &app,
        Method::POST,
        "/api/providers/non-existent-id/test",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], json!("Connection not found"));

    // 3. POST /api/providers/{id}/test - existing seeded connection (conn-openai has apiKey "sk-openai")
    let (status, body, _) = req_json(
        &app,
        Method::POST,
        "/api/providers/conn-openai/test",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["valid"], json!(true));
    assert_eq!(body["error"], Value::Null);
    assert_eq!(body["refreshed"], json!(false));
}

#[tokio::test]
async fn test_models_test_endpoint() {
    let (_scratch, db) = seeded_db();
    let app = app_router(db);

    // 1. Model with no active connection (e.g. groq - no connection in seed)
    let (status, body, _) = req_json(
        &app,
        Method::POST,
        "/api/models/test",
        Some(json!({ "model": "groq/llama-3.1-8b-instant" })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], json!(false));
    assert_eq!(
        body["error"],
        json!("No active connection configured for provider `groq`")
    );
}

// ── 3. Combo CRUD ──────────────────────────────────────────────────────────

#[tokio::test]
async fn test_combo_crud() {
    let (_scratch, db) = seeded_db();
    let app = app_router(db);

    // List combos
    let (status, body, _) = req_json(&app, Method::GET, "/api/combos", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let initial_count = body["combos"].as_array().unwrap().len();

    // Create combo
    let new_combo = json!({
        "name": "super-fast",
        "kind": "fallback",
        "models": ["openai/gpt-4o", "anthropic/claude-3-5-sonnet"]
    });
    let (status, body, _) =
        req_json(&app, Method::POST, "/api/combos", Some(new_combo), None).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = body["id"].as_str().expect("id is string").to_string();
    assert_eq!(body["name"], json!("super-fast"));
    assert_eq!(body["kind"], json!("fallback"));
    assert_eq!(
        body["models"],
        json!(["openai/gpt-4o", "anthropic/claude-3-5-sonnet"])
    );

    // Get combo by id
    let (status, body, _) =
        req_json(&app, Method::GET, &format!("/api/combos/{id}"), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], json!(id));
    assert_eq!(body["name"], json!("super-fast"));

    // List combos has +1
    let (status, body, _) = req_json(&app, Method::GET, "/api/combos", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["combos"].as_array().unwrap().len(), initial_count + 1);

    // Update combo
    let updates = json!({
        "name": "super-fast-v2",
        "kind": "round-robin",
        "models": ["google/gemini-2.0-flash"]
    });
    let (status, body, _) = req_json(
        &app,
        Method::PUT,
        &format!("/api/combos/{id}"),
        Some(updates),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], json!("super-fast-v2"));
    assert_eq!(body["kind"], json!("round-robin"));
    assert_eq!(body["models"], json!(["google/gemini-2.0-flash"]));

    // Delete combo
    let (status, body, _) = req_json(
        &app,
        Method::DELETE,
        &format!("/api/combos/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], json!(true));

    // Get after delete returns 404
    let (status, _, _) =
        req_json(&app, Method::GET, &format!("/api/combos/{id}"), None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ── 4. Key CRUD ────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_key_crud() {
    let (_scratch, db) = seeded_db();
    let app = app_router(db);

    // List keys
    let (status, body, _) = req_json(&app, Method::GET, "/api/keys", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let initial_count = body["keys"].as_array().unwrap().len();

    // Create key without passing explicit key: server generates sk-... format
    let new_key_req = json!({
        "name": "Frontend Test Key"
    });
    let (status, body, _) =
        req_json(&app, Method::POST, "/api/keys", Some(new_key_req), None).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = body["id"].as_str().expect("id is string").to_string();
    let generated_key = body["key"].as_str().expect("key is string").to_string();
    assert_eq!(body["name"], json!("Frontend Test Key"));
    assert_eq!(body["isActive"], json!(true));
    assert!(generated_key.starts_with("sk-"));
    // Key must satisfy the upstream CRC checksum
    assert!(saga_auth::verify_api_key_crc(&generated_key));

    // Get key by id
    let (status, body, _) =
        req_json(&app, Method::GET, &format!("/api/keys/{id}"), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["key"]["id"], json!(id));

    // List keys has +1
    let (status, body, _) = req_json(&app, Method::GET, "/api/keys", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["keys"].as_array().unwrap().len(), initial_count + 1);

    // Update key: toggle active to false and rename
    let updates = json!({
        "name": "Deactivated Key",
        "isActive": false
    });
    let (status, body, _) = req_json(
        &app,
        Method::PUT,
        &format!("/api/keys/{id}"),
        Some(updates),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["key"]["name"], json!("Deactivated Key"));
    assert_eq!(body["key"]["isActive"], json!(false));

    // Delete key
    let (status, body, _) =
        req_json(&app, Method::DELETE, &format!("/api/keys/{id}"), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["message"], json!("Key deleted successfully"));

    // Get after delete returns 404
    let (status, _, _) =
        req_json(&app, Method::GET, &format!("/api/keys/{id}"), None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ── 5. SPA Fallback & Static Assets ────────────────────────────────────────

#[tokio::test]
async fn test_spa_fallback_and_static_assets() {
    let (_scratch, db) = seeded_db();

    // Create a temporary mock UI directory
    let ui_scratch = fixture_dir();
    let ui_dir = ui_scratch.0.clone();
    std::fs::create_dir_all(ui_dir.join("dashboard")).unwrap();
    std::fs::create_dir_all(ui_dir.join("dashboard/providers")).unwrap();
    std::fs::create_dir_all(ui_dir.join("dashboard/combos")).unwrap();
    std::fs::create_dir_all(ui_dir.join("login")).unwrap();
    std::fs::create_dir_all(ui_dir.join("_astro")).unwrap();

    std::fs::write(
        ui_dir.join("dashboard/index.html"),
        "<!doctype html><title>Dashboard</title><h1>Dashboard Shell</h1>",
    )
    .unwrap();
    std::fs::write(
        ui_dir.join("dashboard/providers/index.html"),
        "<!doctype html><title>Providers</title><h1>Providers Page</h1>",
    )
    .unwrap();
    std::fs::write(
        ui_dir.join("dashboard/combos/index.html"),
        "<!doctype html><title>Combos</title><h1>Combos Page</h1>",
    )
    .unwrap();
    std::fs::write(
        ui_dir.join("login/index.html"),
        "<!doctype html><title>Login</title><h1>Login Page</h1>",
    )
    .unwrap();
    std::fs::write(
        ui_dir.join("_astro/test.12345.js"),
        "console.log('astro script');",
    )
    .unwrap();

    let settings = SettingsCache::load(&db).expect("settings cache");
    let app = build_router_with_assets(build_state(shared(db), settings), Some(ui_dir.clone()));

    // Helper to get raw response
    async fn fetch_raw(
        app: &axum::Router,
        path: &str,
    ) -> (StatusCode, String, Option<String>) {
        let req = Request::builder()
            .method(Method::GET)
            .uri(path)
            .header("x-9r-real-ip", "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let ct = res
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).to_string(), ct)
    }

    // 1. /dashboard serves HTML directly with 200 OK
    let (status, body, ct) = fetch_raw(&app, "/dashboard").await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.unwrap_or_default().starts_with("text/html"));
    assert!(body.contains("Dashboard Shell"));

    // 2. /dashboard/providers serves HTML with 200 OK
    let (status, body, ct) = fetch_raw(&app, "/dashboard/providers").await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.unwrap_or_default().starts_with("text/html"));
    assert!(body.contains("Providers Page"));

    // 3. /dashboard/combos serves HTML with 200 OK
    let (status, body, ct) = fetch_raw(&app, "/dashboard/combos").await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.unwrap_or_default().starts_with("text/html"));
    assert!(body.contains("Combos Page"));

    // 4. /login serves HTML with 200 OK
    let (status, body, ct) = fetch_raw(&app, "/login").await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.unwrap_or_default().starts_with("text/html"));
    assert!(body.contains("Login Page"));

    // 5. Client-side deep link without directory on disk falls back to dashboard/index.html
    let (status, body, ct) = fetch_raw(&app, "/dashboard/custom-deep-link").await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.unwrap_or_default().starts_with("text/html"));
    assert!(body.contains("Dashboard Shell"));

    // 6. Real asset is served with 200 OK
    let (status, body, ct) = fetch_raw(&app, "/_astro/test.12345.js").await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.unwrap_or_default().contains("javascript"));
    assert!(body.contains("astro script"));

    // 7. Missing asset path returns 404 JSON, NOT HTML
    let (status, body, ct) = fetch_raw(&app, "/_astro/missing.js").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(ct.as_deref(), Some("application/json"));
    assert!(!body.contains("<!doctype html>"));
    assert!(body.contains("\"error\""));

    // 8. Missing generic asset (.png) returns 404 JSON
    let (status, body, ct) = fetch_raw(&app, "/missing-logo.png").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(ct.as_deref(), Some("application/json"));
    assert!(!body.contains("<!doctype html>"));

    // Clean up
    let _ = std::fs::remove_dir_all(&ui_dir);
}

#[tokio::test]
async fn test_real_ui_dist_serving() {
    let dist_path = std::path::Path::new("../../ui/dist");
    let dist = if dist_path.join("dashboard/index.html").is_file() {
        Some(dist_path.to_path_buf())
    } else if std::path::Path::new("ui/dist/dashboard/index.html").is_file() {
        Some(std::path::PathBuf::from("ui/dist"))
    } else {
        None
    };

    if let Some(dist) = dist {
        let (_scratch, db) = seeded_db();
        let settings = SettingsCache::load(&db).expect("settings cache");
        let app = build_router_with_assets(build_state(shared(db), settings), Some(dist));

        async fn fetch_raw(
            app: &axum::Router,
            path: &str,
        ) -> (StatusCode, String, Option<String>) {
            let req = Request::builder()
                .method(Method::GET)
                .uri(path)
                .header("x-9r-real-ip", "127.0.0.1")
                .body(Body::empty())
                .unwrap();
            let res = app.clone().oneshot(req).await.unwrap();
            let status = res.status();
            let ct = res
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
            (status, String::from_utf8_lossy(&bytes).to_string(), ct)
        }

        // Test /dashboard
        let (status, body, ct) = fetch_raw(&app, "/dashboard").await;
        assert_eq!(status, StatusCode::OK);
        assert!(ct.unwrap_or_default().starts_with("text/html"));
        assert!(body.to_ascii_lowercase().contains("<!doctype html>"));

        // Test /dashboard/providers
        let (status, body, ct) = fetch_raw(&app, "/dashboard/providers").await;
        assert_eq!(status, StatusCode::OK);
        assert!(ct.unwrap_or_default().starts_with("text/html"));
        assert!(body.to_ascii_lowercase().contains("<!doctype html>"));

        // Test /dashboard/combos
        let (status, body, ct) = fetch_raw(&app, "/dashboard/combos").await;
        assert_eq!(status, StatusCode::OK);
        assert!(ct.unwrap_or_default().starts_with("text/html"));
        assert!(body.to_ascii_lowercase().contains("<!doctype html>"));

        // Test /login
        let (status, body, ct) = fetch_raw(&app, "/login").await;
        assert_eq!(status, StatusCode::OK);
        assert!(ct.unwrap_or_default().starts_with("text/html"));
        assert!(body.to_ascii_lowercase().contains("<!doctype html>"));
    }
}
