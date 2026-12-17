//! Cache proof — isolated in its own integration-test binary.
//!
//! `SETTINGS_DB_READS` is a process-global atomic (it is what `/api/health`
//! reports), so this assertion cannot share a test binary with other tests
//! that legitimately read settings. Cargo runs each file in `tests/` as a
//! separate process, which gives us a clean counter here.

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::Value;
use tower::ServiceExt;

use saga_config::DataDir;
use saga_db::{shared, Db};
use saga_server::settings::SettingsCache;
use saga_server::{build_router, build_state};

fn seeded_app() -> (std::path::PathBuf, axum::Router) {
    // Both tests in this binary need their own DB, or the second seed trips
    // `UNIQUE constraint failed: settings.id`.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("nr-cacheproof-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let data_dir = DataDir {
        path: dir.clone(),
        db_dir: dir.join("db"),
        data_file: dir.join("db").join("data.sqlite"),
        from_env: true,
    };
    let db = Db::open_or_create(&data_dir).expect("open");
    db.ensure_schema().expect("schema");
    db.execute_batch(include_str!("../../../fixtures/seed.sql"))
        .expect("seed");

    let settings = SettingsCache::load(&db).expect("cache");
    let app = build_router(build_state(shared(db), settings));
    (dir, app)
}

async fn get(app: &axum::Router, path: &str) -> (StatusCode, Value) {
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
    let bytes = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn settings_requests_never_read_sqlite() {
    let (dir, app) = seeded_app();

    let (_, before) = get(&app, "/api/health").await;
    let baseline = before["settingsDbReads"].as_u64().expect("counter");

    for _ in 0..100 {
        let (status, body) = get(&app, "/api/settings").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["requireLogin"], serde_json::json!(false));
    }

    let (_, after) = get(&app, "/api/health").await;
    assert_eq!(
        after["settingsDbReads"].as_u64().unwrap(),
        baseline,
        "100 GETs of /api/settings must not touch SQLite (ArcSwap snapshot)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The `/v1/**` credential gate reads `requireApiKey` from the same `ArcSwap`
/// snapshot as `/api/settings`, so authenticating must not touch SQLite.
#[tokio::test]
async fn v1_requests_never_read_settings_from_sqlite() {
    let (dir, app) = seeded_app();

    let (_, before) = get(&app, "/api/health").await;
    let baseline = before["settingsDbReads"].as_u64().expect("counter");

    for _ in 0..25 {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/models")
                    .header("x-9r-real-ip", "127.0.0.1")
                    // Seed sets requireApiKey=true; this fixture key is active.
                    .header("authorization", "Bearer sk-nr-open-key")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request");
        assert_eq!(res.status(), StatusCode::OK, "valid fixture key must pass the gate");
    }

    let (_, after) = get(&app, "/api/health").await;
    assert_eq!(
        after["settingsDbReads"].as_u64().unwrap(),
        baseline,
        "the /v1 gate must use the settings snapshot, not SQLite"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
