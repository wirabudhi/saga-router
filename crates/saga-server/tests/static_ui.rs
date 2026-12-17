//! Static-UI fallback tests.
//!
//! These boot the real router with an explicit asset directory (no dependency on
//! whether `ui/dist` exists in the working tree) and assert the three behaviours
//! the dashboard relies on:
//!
//! 1. a real file is served with a 200 and its bytes,
//! 2. an unknown HTML path falls back to `dashboard/index.html` (SPA deep links),
//! 3. unknown `/api/**` paths stay JSON 404 and never leak the HTML shell.

use std::path::PathBuf;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use saga_config::DataDir;
use saga_db::{shared, Db};
use saga_server::settings::SettingsCache;
use saga_server::{build_router_with_assets, build_router_with_embedded_assets, build_state};

/// Minimal bundle: an index, a dashboard shell and one hashed asset.
struct UiFixture(PathBuf);

impl Drop for UiFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Tests run in parallel, so every fixture gets its own scratch directory.
fn scratch(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("nr-{tag}-{}-{n}", std::process::id()))
}

fn ui_fixture() -> UiFixture {
    let dir = scratch("ui-fixture");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dashboard")).expect("mkdir dashboard");
    std::fs::create_dir_all(dir.join("_astro")).expect("mkdir _astro");

    std::fs::write(
        dir.join("dashboard/index.html"),
        "<!doctype html><title>Endpoint & Key</title><div id=\"shell\">9Router</div>",
    )
    .expect("write dashboard shell");
    std::fs::write(dir.join("_astro/app.css"), ".bg-bg{background:#FDFAF6}")
        .expect("write asset");

    UiFixture(dir)
}

fn seeded_app(dist: Option<PathBuf>) -> axum::Router {
    let dir = scratch("ui-db");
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
    build_router_with_assets(build_state(shared(db), settings), dist)
}

async fn get(app: &axum::Router, path: &str) -> (StatusCode, Vec<u8>, Option<String>) {
    let res = app
        .clone()
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .expect("request");
    let status = res.status();
    let content_type = res
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = to_bytes(res.into_body(), 1 << 20).await.expect("body");
    (status, body.to_vec(), content_type)
}

#[tokio::test]
async fn serves_existing_asset_with_200() {
    let ui = ui_fixture();
    let app = seeded_app(Some(ui.0.clone()));

    let (status, body, content_type) = get(&app, "/_astro/app.css").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(String::from_utf8_lossy(&body), ".bg-bg{background:#FDFAF6}");
    assert!(
        content_type.unwrap_or_default().contains("css"),
        "stylesheet must keep its content type"
    );
}

#[tokio::test]
async fn unknown_path_falls_back_to_dashboard_shell() {
    let ui = ui_fixture();
    let app = seeded_app(Some(ui.0.clone()));

    // Deep link that has no file on disk — the SPA shell must answer.
    let (status, body, content_type) = get(&app, "/dashboard/providers").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        content_type.as_deref().unwrap_or_default().starts_with("text/html"),
        "SPA fallback must be served as HTML, got {content_type:?}"
    );
    assert!(
        String::from_utf8_lossy(&body).contains("Endpoint & Key"),
        "fallback body must be the dashboard shell"
    );
}

#[tokio::test]
async fn missing_asset_is_404_not_html() {
    let ui = ui_fixture();
    let app = seeded_app(Some(ui.0.clone()));

    // A typo'd script must not be answered with the HTML shell and a 200.
    for path in ["/_astro/missing.js", "/logo.png", "/favicon.ico"] {
        let (status, body, content_type) = get(&app, path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(content_type.as_deref(), Some("application/json"), "{path}");
        assert!(
            !String::from_utf8_lossy(&body).contains("<!doctype html>"),
            "{path} must not return HTML"
        );
    }
}

#[tokio::test]
async fn unknown_api_path_stays_json_404() {
    let ui = ui_fixture();
    let app = seeded_app(Some(ui.0.clone()));

    // `/v1/chat/completions` and `/v1/messages` are real routes since M1, so
    // the "unknown path" assertions use paths that genuinely do not exist.
    for path in [
        "/api/does-not-exist",
        "/v1/does-not-exist",
        "/v1/chat/completions/extra",
    ] {
        let (status, body, content_type) = get(&app, path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(content_type.as_deref(), Some("application/json"), "{path}");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("\"error\""), "{path} → {text}");
        assert!(
            !text.contains("<!doctype html>"),
            "{path} must not leak the HTML shell"
        );
    }
}

#[tokio::test]
async fn proxy_routes_are_post_only() {
    let ui = ui_fixture();
    let app = seeded_app(Some(ui.0.clone()));

    // GET on the proxy surface must not 404 into the SPA shell, and must not
    // be mistaken for a valid call. Axum answers 405 with an empty body, which
    // is the correct status; only the "no HTML" part matters here.
    for path in ["/v1/chat/completions", "/v1/messages"] {
        let (status, body, _content_type) = get(&app, path).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{path}");
        assert!(!String::from_utf8_lossy(&body).contains("<!doctype html>"));
    }
}

#[tokio::test]
async fn api_routes_still_work_with_ui_attached() {
    let ui = ui_fixture();
    let app = seeded_app(Some(ui.0.clone()));

    let (status, body, _) = get(&app, "/api/health").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["ok"], serde_json::json!(true));

    let (status, body, _) = get(&app, "/api/keys").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["keys"].as_array().map(Vec::len), Some(2));
}

#[tokio::test]
async fn missing_bundle_returns_actionable_json() {
    let app = seeded_app(None);

    let (status, body, content_type) = get(&app, "/dashboard").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(content_type.as_deref(), Some("application/json"));
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["error"], serde_json::json!("UI bundle not found"));
    assert!(
        json["hint"].as_str().unwrap_or_default().contains("npm run build"),
        "hint must tell the operator how to fix it"
    );

    // The API is unaffected by a missing bundle.
    let (status, _, _) = get(&app, "/api/health").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
#[ignore = "needs an embedded dashboard bundle; the Rust/WASM UI is not built yet (Fase 3)"]
async fn serves_embedded_ui_bundle() {
    let dir = scratch("ui-embedded-db");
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
    let app = build_router_with_embedded_assets(build_state(shared(db), settings));

    // 1. Root /dashboard serves HTML
    let (status, body, ct) = get(&app, "/dashboard").await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.as_deref().unwrap_or_default().starts_with("text/html"));
    let html = String::from_utf8(body).unwrap();
    assert!(html.to_ascii_lowercase().contains("<!doctype html>"));

    // 2. Client route falls back to SPA dashboard shell
    let (status, body, ct) = get(&app, "/dashboard/providers/kiro").await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.as_deref().unwrap_or_default().starts_with("text/html"));
    let html = String::from_utf8(body).unwrap();
    assert!(html.to_ascii_lowercase().contains("<!doctype html>"));

    // 3. Known page route like /login
    let (status, body, ct) = get(&app, "/login").await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.as_deref().unwrap_or_default().starts_with("text/html"));
    assert!(!body.is_empty());

    // 4. Missing asset with file extension returns 404 JSON, not HTML
    let (status, body, ct) = get(&app, "/_astro/nonexistent.js").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(ct.as_deref(), Some("application/json"));
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["error"], serde_json::json!("Not found"));

    // 5. API routes still work
    let (status, body, _) = get(&app, "/api/health").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["ok"], true);
}
