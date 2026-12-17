//! Golden tests for the M0 HTTP surface.
//!
//! Builds a real `data.sqlite` from `fixtures/seed.sql` in a scratch dir, boots
//! the router in-process with `tower::ServiceExt::oneshot`, and asserts the
//! exact response shapes the dashboard consumes.
//!
//! These are *shape* assertions (upstream parity), not snapshot tests: every
//! field checked here corresponds to a `GET /api/**` contract documented in
//! `docs/02-PORTING-MATRIX.md`.

use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

use saga_config::DataDir;
use saga_db::{shared, Db};
use saga_server::{build_router, build_state, APP_VERSION};
use saga_server::settings::SettingsCache;

/// Scratch data dir, removed on drop.
struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture_dir() -> Scratch {
    // macOS wall-clock resolution is coarse enough that parallel test threads
    // can observe the same `SystemTime::now()`, so key the dir on a counter.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "nr-golden-{}-{}",
        std::process::id(),
        n
    ));
    let _ = std::fs::remove_dir_all(&dir);
    Scratch(dir)
}

/// Materialize `fixtures/seed.sql` into `<scratch>/db/data.sqlite`.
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

fn router(db: Db) -> axum::Router {
    let settings = SettingsCache::load(&db).expect("settings cache");
    build_router(build_state(shared(db), settings))
}

async fn get_json(app: &axum::Router, path: &str) -> (StatusCode, Value, axum::http::HeaderMap) {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(path)
                .header("x-9r-real-ip", "127.0.0.1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request");
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = to_bytes(res.into_body(), 4 * 1024 * 1024)
        .await
        .expect("body");
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value, headers)
}

// ── /api/health ───────────────────────────────────────────────────────────

#[tokio::test]
async fn health_reports_ok_and_cache_counter() {
    let (_scratch, db) = seeded_db();
    let app = router(db);
    let (status, body, _) = get_json(&app, "/api/health").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], json!(true));
    assert_eq!(body["version"], json!(APP_VERSION));
    assert!(
        body["settingsDbReads"].is_u64(),
        "settingsDbReads must be an integer, got {}",
        body["settingsDbReads"]
    );
}

// ── /api/version ──────────────────────────────────────────────────────────

#[tokio::test]
async fn version_shape() {
    let (_scratch, db) = seeded_db();
    let app = router(db);
    let (status, body, _) = get_json(&app, "/api/version").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["currentVersion"], json!(APP_VERSION));
    assert!(body.get("latestVersion").is_some(), "latestVersion key present");
    assert_eq!(body["hasUpdate"], json!(false));
    assert_eq!(body.as_object().unwrap().len(), 3);
}

// ── /api/settings ─────────────────────────────────────────────────────────

#[tokio::test]
async fn settings_merges_defaults_and_strips_secrets() {
    let (_scratch, db) = seeded_db();
    let app = router(db);
    let (status, body, headers) = get_json(&app, "/api/settings").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("cache-control").unwrap(),
        "no-store",
        "settings must never be cached"
    );

    // Stored values win.
    assert_eq!(body["requireLogin"], json!(false));
    assert_eq!(body["stickyRoundRobinLimit"], json!(5));
    // Defaults fill the gaps (upstream DEFAULT_SETTINGS).
    assert_eq!(body["comboStrategy"], json!("fallback"));
    assert_eq!(body["headroomTimeoutMs"], json!(3000));
    assert_eq!(body["rtkEnabled"], json!(true));

    // Secrets never leave the process.
    assert!(!body.as_object().unwrap().contains_key("password"));
    assert!(!body.as_object().unwrap().contains_key("oidcClientSecret"));

    // Derived flags.
    assert_eq!(body["hasPassword"], json!(true));
    assert_eq!(body["oidcConfigured"], json!(true));
    assert!(body["enableRequestLogs"].is_boolean());
    assert!(body["enableTranslator"].is_boolean());

    // capacityAdapter model rename is applied on read.
    assert_eq!(
        body["capacityAdapter"]["vision"]["models"][0],
        json!("oc/mimo-v2.6-flash-free")
    );
}

#[tokio::test]
async fn settings_patch_persists_and_swaps_cache() {
    let (_scratch, db) = seeded_db();
    let app = router(db);

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri("/api/settings")
                .header("content-type", "application/json")
                .header("x-9r-real-ip", "127.0.0.1")
                .body(Body::from(r#"{"cavemanEnabled":true,"password":"should-be-stripped"}"#))
                .unwrap(),
        )
        .await
        .expect("patch");
    assert_eq!(res.status(), StatusCode::OK);

    let (_, body, _) = get_json(&app, "/api/settings").await;
    assert_eq!(body["cavemanEnabled"], json!(true), "patch is visible after swap");
    assert!(!body.as_object().unwrap().contains_key("password"));
}

// ── /api/providers ────────────────────────────────────────────────────────

#[tokio::test]
async fn providers_strip_secrets_and_sort_by_priority() {
    let (_scratch, db) = seeded_db();
    let app = router(db);
    let (status, body, _) = get_json(&app, "/api/providers").await;

    assert_eq!(status, StatusCode::OK);
    let conns = body["connections"].as_array().expect("connections array");
    assert_eq!(conns.len(), 5);

    // Upstream order (`connectionsRepo.js:98-102`): stable sort on
    // `(priority || 999)`. NULL *and* 0 both sink to the end — `0` is falsy in
    // JS — and ties keep table order. Verified against the JS reference.
    let order: Vec<&str> = conns.iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(
        order,
        ["conn-openai", "conn-bedrock", "conn-noname", "conn-compat", "conn-zero"]
    );

    // No API key / token survives anywhere in the payload. Note: upstream
    // `toProviderConnectionResponse` only removes apiKey/accessToken/
    // refreshToken/idToken (+ providerSpecificData.sessionToken for AWS-form
    // providers), so `accessKeyId`/`secretAccessKey` are *kept* — parity, not
    // an oversight.
    let raw = body.to_string();
    for secret in ["sk-fixture-secret", "sk-compat", "session-secret"] {
        assert!(!raw.contains(secret), "leaked secret {secret}");
    }

    // Flat columns + data-blob spread.
    assert_eq!(conns[0]["provider"], json!("openai"));
    assert_eq!(conns[0]["authType"], json!("apikey"));
    assert_eq!(conns[0]["isActive"], json!(true));
    assert_eq!(conns[0]["testStatus"], json!("active"));

    // Bedrock: providerSpecificData.sessionToken stripped, region kept.
    assert_eq!(conns[1]["providerSpecificData"]["region"], json!("us-east-1"));
    assert!(conns[1]["providerSpecificData"].get("sessionToken").is_none());

    // Compatible provider: name falls back to nodeName, inactive stays false.
    let compat = conns.iter().find(|c| c["id"] == json!("conn-compat")).unwrap();
    assert_eq!(compat["name"], json!("Local Llama"));
    assert_eq!(compat["isActive"], json!(false));

    // Non-compatible provider with a NULL name keeps `null` (upstream `name: c.name`).
    let noname = conns.iter().find(|c| c["id"] == json!("conn-noname")).unwrap();
    assert_eq!(noname["name"], Value::Null);

    // OAuth tokens are stripped even though the provider is not AWS-form.
    assert!(noname.get("accessToken").is_none());
    assert!(noname.get("refreshToken").is_none());
}

#[tokio::test]
async fn provider_by_id_and_404() {
    let (_scratch, db) = seeded_db();
    let app = router(db);

    let (status, body, _) = get_json(&app, "/api/providers/conn-openai").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["connection"]["id"], json!("conn-openai"));
    assert!(body["connection"].get("apiKey").is_none());

    let (status, body, _) = get_json(&app, "/api/providers/nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], json!("Connection not found"));
}

// ── /api/combos, /api/keys ────────────────────────────────────────────────

#[tokio::test]
async fn combos_shape() {
    let (_scratch, db) = seeded_db();
    let app = router(db);
    let (status, body, _) = get_json(&app, "/api/combos").await;

    assert_eq!(status, StatusCode::OK);
    let combos = body["combos"].as_array().expect("combos array");
    assert_eq!(combos.len(), 1);
    assert_eq!(combos[0]["name"], json!("fast-fallback"));
    assert_eq!(combos[0]["kind"], json!("fallback"));
    assert_eq!(combos[0]["models"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn keys_fold_access_columns() {
    let (_scratch, db) = seeded_db();
    let app = router(db);
    let (status, body, _) = get_json(&app, "/api/keys").await;

    assert_eq!(status, StatusCode::OK);
    let keys = body["keys"].as_array().expect("keys array");
    assert_eq!(keys.len(), 2);

    assert_eq!(keys[0]["access"]["restricted"], json!(true));
    assert_eq!(keys[0]["access"]["allow"], json!(["gpt-5", "claude-4"]));
    assert_eq!(keys[1]["access"]["restricted"], json!(false));
    assert_eq!(keys[1]["access"]["allow"], json!([]));
    assert!(keys[0].get("accessAllow").is_none(), "flat columns folded");
}

// ── routing edges ─────────────────────────────────────────────────────────

#[tokio::test]
async fn unknown_api_route_is_404() {
    let (_scratch, db) = seeded_db();
    let app = router(db);
    let res = app
        .oneshot(
            Request::builder()
                .uri("/api/does-not-exist")
                .header("x-9r-real-ip", "127.0.0.1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

/// The server must start from an existing DB only (M0 never fabricates data).
#[test]
fn missing_database_is_an_error() {
    let scratch = fixture_dir();
    let data_dir = DataDir {
        path: scratch.0.clone(),
        db_dir: scratch.0.join("db"),
        data_file: scratch.0.join("db").join("data.sqlite"),
        from_env: true,
    };
    let err = Db::open_existing(&data_dir).expect_err("must fail without data.sqlite");
    assert!(err.to_string().contains("not found"), "got {err}");
}

/// The state builder is `Arc`-shared across tasks (compile-time shape check).
#[test]
fn state_is_arc_shared() {
    let (_scratch, db) = seeded_db();
    let settings = SettingsCache::load(&db).unwrap();
    let state = build_state(shared(db), settings);
    let cloned: Arc<_> = state.clone();
    assert_eq!(Arc::strong_count(&cloned), 2);
}
