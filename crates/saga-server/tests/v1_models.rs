//! `GET /v1/models` and the `/v1/**` API key gate.
//!
//! Boots the real router against the seeded fixture DB in-process
//! (`tower::ServiceExt::oneshot`) and asserts the OpenAI contract plus the
//! three auth outcomes:
//!
//! 1. `requireApiKey=false` + loopback → allowed without a key,
//! 2. `requireApiKey=true` → missing/invalid keys are 401, a fixture key passes,
//! 3. a remote (non-loopback) caller never gets the local bypass.

use axum::body::{to_bytes, Body};
use axum::http::{header, HeaderMap, Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

use saga_auth::key_crc;
use saga_config::DataDir;
use saga_core::ModelCatalog;
use saga_db::{shared, Db};
use saga_server::settings::SettingsCache;
use saga_server::{build_router, build_state};

/// Scratch data dir, removed on drop.
struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch(tag: &str) -> Scratch {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("nr-v1models-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    Scratch(dir)
}

/// Seed `fixtures/seed.sql`, then optionally rewrite the settings blob so the
/// key gate can be exercised in both modes.
fn seeded_app(require_api_key: bool) -> (Scratch, axum::Router) {
    let scratch = scratch(if require_api_key { "strict" } else { "open" });
    let data_dir = DataDir {
        path: scratch.0.clone(),
        db_dir: scratch.0.join("db"),
        data_file: scratch.0.join("db").join("data.sqlite"),
        from_env: true,
    };
    let db = Db::open_or_create(&data_dir).expect("open fixture db");
    db.ensure_schema().expect("schema");
    db.execute_batch(include_str!("../../../fixtures/seed.sql"))
        .expect("seed fixture");
    db.execute_batch(&format!(
        r#"UPDATE settings SET data = '{{"requireLogin":false,"requireApiKey":{require_api_key}}}' WHERE id = 1;"#
    ))
    .expect("rewrite settings");

    let settings = SettingsCache::load(&db).expect("settings cache");
    (scratch, build_router(build_state(shared(db), settings)))
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

async fn get(
    app: &axum::Router,
    path: &str,
    peer: Option<&str>,
    api_key: Option<&str>,
) -> Reply {
    let mut builder = Request::builder().uri(path);
    if let Some(peer) = peer {
        builder = builder.header("x-9r-real-ip", peer);
    }
    if let Some(key) = api_key {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {key}"));
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .expect("request");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("body");
    Reply {
        status,
        headers,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

const LOOPBACK: &str = "127.0.0.1";
/// Fixture key from `fixtures/seed.sql` (`isActive = 1`, unrestricted).
const FIXTURE_KEY: &str = "sk-nr-open-key";

// ── GET /v1/models ────────────────────────────────────────────────────────

#[tokio::test]
async fn models_returns_openai_list_shape() {
    let (_scratch, app) = seeded_app(false);
    let reply = get(&app, "/v1/models", Some(LOOPBACK), None).await;

    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.headers.get(header::CONTENT_TYPE).unwrap(),
        "application/json"
    );
    assert_eq!(
        reply.headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(),
        "*",
        "upstream answers this route with a wildcard CORS header"
    );

    assert_eq!(reply.body["object"], json!("list"));
    let data = reply.body["data"].as_array().expect("data array");
    assert!(!data.is_empty(), "catalog must not be empty");

    // Every element is an OpenAI model object.
    for entry in data {
        let obj = entry.as_object().expect("model object");
        assert!(obj["id"].as_str().is_some_and(|s| s.contains('/')), "{entry}");
        assert_eq!(obj["object"], json!("model"));
        assert!(obj["created"].as_i64().is_some_and(|c| c > 0), "{entry}");
        assert!(obj["owned_by"].as_str().is_some_and(|s| !s.is_empty()), "{entry}");
        // `id` must be `{owned_by}/{model}`.
        let id = obj["id"].as_str().unwrap();
        let owned = obj["owned_by"].as_str().unwrap();
        assert!(id.starts_with(&format!("{owned}/")), "{id} vs {owned}");
    }

    // Ids are unique — an OpenAI list must not repeat a model.
    let mut ids: Vec<&str> = data.iter().map(|e| e["id"].as_str().unwrap()).collect();
    let total = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), total, "duplicate model ids in /v1/models");
}

#[tokio::test]
async fn models_count_matches_catalog() {
    let (_scratch, app) = seeded_app(false);
    let reply = get(&app, "/v1/models", Some(LOOPBACK), None).await;

    let catalog = ModelCatalog::embedded().expect("catalog");
    let data = reply.body["data"].as_array().expect("data array");

    assert_eq!(
        data.len(),
        catalog.len(),
        "unfiltered /v1/models must list the whole catalog"
    );
    assert_eq!(catalog.len(), 1389, "1,393 rows minus 4 duplicate ids");

    // Spot-check a well-known entry end to end.
    let gpt4o = data
        .iter()
        .find(|e| e["id"] == json!("openai/gpt-4o"))
        .expect("openai/gpt-4o present");
    assert_eq!(gpt4o["object"], json!("model"));
    assert_eq!(gpt4o["owned_by"], json!("openai"));
    assert_eq!(gpt4o["created"], json!(catalog.created()));
    assert_eq!(gpt4o["context_length"], json!(128_000));
    assert_eq!(gpt4o["max_completion_tokens"], json!(16_384));
    assert_eq!(gpt4o["kind"], json!("llm"));
    assert_eq!(gpt4o["capabilities"]["vision"], json!(true));
}

#[tokio::test]
async fn models_kind_filter_matches_meta() {
    let (_scratch, app) = seeded_app(false);
    let reply = get(&app, "/v1/models?kind=llm", Some(LOOPBACK), None).await;

    assert_eq!(reply.status, StatusCode::OK);
    let data = reply.body["data"].as_array().expect("data array");
    assert_eq!(data.len(), 995, "llm rows after dedupe (meta.json: 996)");
    assert!(data.iter().all(|e| e["kind"] == json!("llm")));

    // Unknown kind → empty list, still a valid envelope.
    let reply = get(&app, "/v1/models?kind=nope", Some(LOOPBACK), None).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body["data"].as_array().map(Vec::len), Some(0));
}

// ── API key gate ──────────────────────────────────────────────────────────

#[tokio::test]
async fn local_request_bypasses_key_when_not_required() {
    let (_scratch, app) = seeded_app(false);
    for path in ["/v1/models", "/v1/models?kind=llm"] {
        let reply = get(&app, path, Some(LOOPBACK), None).await;
        assert_eq!(reply.status, StatusCode::OK, "{path} without a key");
    }
}

#[tokio::test]
async fn missing_key_is_401_when_required() {
    let (_scratch, app) = seeded_app(true);
    let reply = get(&app, "/v1/models", Some(LOOPBACK), None).await;

    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.body["error"]["type"], json!("authentication_error"));
    assert_eq!(reply.body["error"]["code"], json!("invalid_api_key"));
    assert_eq!(reply.body["error"]["message"], json!("Missing API key"));
    // No catalog leaked on the error path.
    assert!(reply.body.get("data").is_none());
}

#[tokio::test]
async fn invalid_key_is_401_when_required() {
    let (_scratch, app) = seeded_app(true);
    let reply = get(&app, "/v1/models", Some(LOOPBACK), Some("sk-not-a-real-key")).await;

    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.body["error"]["message"], json!("Invalid API key"));
}

#[tokio::test]
async fn valid_fixture_key_is_accepted_when_required() {
    let (_scratch, app) = seeded_app(true);
    let reply = get(&app, "/v1/models", Some(LOOPBACK), Some(FIXTURE_KEY)).await;

    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body["object"], json!("list"));
    assert!(!reply.body["data"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn key_works_via_x_api_key_header() {
    let (_scratch, app) = seeded_app(true);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .header("x-api-key", FIXTURE_KEY)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request");
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn remote_caller_needs_a_key_even_when_not_required() {
    let (_scratch, app) = seeded_app(false);

    // `requireApiKey=false` only exempts *local* callers.
    let reply = get(&app, "/v1/models", Some("203.0.113.7"), None).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.body["error"]["message"], json!("Missing API key"));

    // The same remote caller with a valid key is fine.
    let reply = get(&app, "/v1/models", Some("203.0.113.7"), Some(FIXTURE_KEY)).await;
    assert_eq!(reply.status, StatusCode::OK);

    // A reverse-proxied request is never local, even from a loopback socket.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .header("x-9r-real-ip", LOOPBACK)
                .header("x-9r-via-proxy", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn generated_new_format_key_validates() {
    // A `sk-{machineId}-{keyId}-{crc8}` key with a correct checksum must pass
    // the checksum stage and then be found (or not) in `apiKeys`. Here the row
    // exists, so the request succeeds.
    let scratch = scratch("newformat");
    let data_dir = DataDir {
        path: scratch.0.clone(),
        db_dir: scratch.0.join("db"),
        data_file: scratch.0.join("db").join("data.sqlite"),
        from_env: true,
    };
    let db = Db::open_or_create(&data_dir).expect("open db");
    db.ensure_schema().expect("schema");
    db.execute_batch(include_str!("../../../fixtures/seed.sql"))
        .expect("seed");

    let key = format!("sk-machine12345678-keyabc-{}", key_crc("machine12345678", "keyabc"));
    db.execute_batch(&format!(
        "INSERT INTO apiKeys(id, key, name, machineId, isActive, createdAt, accessRestricted, accessAllow)
         VALUES('key-new', '{key}', 'Generated', 'machine12345678', 1, '2026-02-01T00:00:00.000Z', 0, NULL);"
    ))
    .expect("insert generated key");

    let settings = SettingsCache::load(&db).expect("settings cache");
    let app = build_router(build_state(shared(db), settings));

    let reply = get(&app, "/v1/models", Some(LOOPBACK), Some(&key)).await;
    assert_eq!(reply.status, StatusCode::OK);

    // Flip one hex char of the checksum: rejected before any DB lookup.
    let tampered = format!(
        "sk-machine12345678-keyabc-{}",
        if key.ends_with('0') { "1".repeat(8) } else { "0".repeat(8) }
    );
    let reply = get(&app, "/v1/models", Some(LOOPBACK), Some(&tampered)).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn unknown_v1_path_stays_404_not_401() {
    // The key gate is scoped to registered `/v1` routes, so a typo is a JSON
    // 404 (matching `static_ui.rs`) instead of a misleading auth error.
    let (_scratch, app) = seeded_app(true);
    let reply = get(&app, "/v1/does-not-exist", Some(LOOPBACK), None).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.body["error"], json!("Not found"));
}

#[tokio::test]
async fn models_response_is_not_cached() {
    let (_scratch, app) = seeded_app(false);
    let reply = get(&app, "/v1/models", Some(LOOPBACK), None).await;
    assert_eq!(reply.headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
}

