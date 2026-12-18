//! The /admin dashboard: who may use it and that edits apply live.
#![cfg(feature = "dashboard")]

mod common;

use std::sync::Arc;

use saga_store::Store;

const CONFIG: &str = r#"
[[providers]]
id = "river"
base_url = "{UP}/v1"
models = ["m1"]

  [[providers.accounts]]
  name = "a1"
  api_key = "secret-token-a1"
"#;

fn client() -> reqwest::Client {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap()
}

async fn post(url: &str, path: &str, origin: Option<&str>, body: &str) -> reqwest::Response {
    let mut req = client()
        .post(format!("{url}{path}"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body.to_string());
    if let Some(o) = origin {
        req = req.header("origin", o);
    }
    req.send().await.unwrap()
}

#[tokio::test]
async fn local_dashboard_edits_apply_live_and_never_echo_secrets() {
    let (up, _) = common::start_upstream().await;
    let rig = common::start_router(CONFIG, &up).await;
    let origin = rig.url.clone();

    let page = client().get(format!("{}/admin", rig.url)).send().await.unwrap();
    assert_eq!(page.status(), 200);
    assert!(page.headers()["content-security-policy"].to_str().unwrap().contains("default-src 'none'"));
    assert!(page.text().await.unwrap().contains("Overview"));

    // Cross-site and Origin-less posts are refused.
    assert_eq!(post(&rig.url, "/admin/keys", None, "name=x").await.status(), 403);
    assert_eq!(post(&rig.url, "/admin/keys", Some("http://evil.example"), "name=x").await.status(), 403);

    // A new key is shown once, in the POST answer.
    let made = post(&rig.url, "/admin/keys", Some(&origin), "name=laptop").await;
    assert_eq!(made.status(), 200);
    assert!(made.text().await.unwrap().contains("code class=\"secret\">saga_"), "plaintext key shown once");
    assert_eq!(rig.store.list_keys().unwrap().len(), 2);

    // Adding an account changes the live config at once.
    let added = post(&rig.url, "/admin/providers/river/accounts", Some(&origin), "name=a2&api_key=secret-token-a2&enabled=1").await;
    assert_eq!(added.status(), 303);
    let cfg = rig.state.config();
    let a2 = cfg.providers[0].accounts.iter().find(|a| a.name == "a2").expect("account added");
    assert_eq!(a2.api_key.as_deref(), Some("secret-token-a2"));

    // Editing with a blank key keeps the stored one.
    post(&rig.url, "/admin/providers/river/accounts/a2", Some(&origin), "api_key=&priority=5&enabled=1").await;
    let cfg = rig.state.config();
    let a2 = cfg.providers[0].accounts.iter().find(|a| a.name == "a2").unwrap();
    assert_eq!((a2.api_key.as_deref(), a2.priority), (Some("secret-token-a2"), 5));

    // Pages never print stored tokens.
    let html = client().get(format!("{}/admin/providers/river", rig.url)).send().await.unwrap().text().await.unwrap();
    assert!(!html.contains("secret-token"), "tokens must not appear in pages");

    // Invalid edits are refused and change nothing.
    post(&rig.url, "/admin/combos", Some(&origin), "name=c&models=nobody%2Fmissing").await;
    assert!(rig.state.config().combos.is_empty());
}

#[tokio::test]
async fn foreign_host_is_refused_without_a_password() {
    let (up, _) = common::start_upstream().await;
    let rig = common::start_router(CONFIG, &up).await;
    let resp = client().get(format!("{}/admin", rig.url)).header("host", "evil.example").send().await.unwrap();
    assert_eq!(resp.status(), 403, "DNS rebinding guard");
}

#[tokio::test]
async fn password_mode_requires_signing_in() {
    let (up, _) = common::start_upstream().await;
    let store = Arc::new(Store::open_in_memory().unwrap());
    store
        .put_setting(saga_server::dashboard::PASSWORD_SETTING, &saga_server::dashboard::hash_password("long enough pw").unwrap())
        .unwrap();
    let rig = common::start_router_with_store(CONFIG, &up, store).await;
    let origin = rig.url.clone();

    let resp = client().get(format!("{}/admin", rig.url)).send().await.unwrap();
    assert_eq!(resp.status(), 303);
    assert_eq!(resp.headers()["location"], "/admin/login");

    assert_eq!(post(&rig.url, "/admin/login", Some(&origin), "password=wrong").await.status(), 401);
    let ok = post(&rig.url, "/admin/login", Some(&origin), "password=long+enough+pw").await;
    assert_eq!(ok.status(), 303);
    let cookie = ok.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    assert!(ok.headers()["set-cookie"].to_str().unwrap().contains("HttpOnly"));

    let page = client().get(format!("{}/admin", rig.url)).header("cookie", &cookie).send().await.unwrap();
    assert_eq!(page.status(), 200);
    let bad = client().get(format!("{}/admin", rig.url)).header("cookie", "saga_admin=forged").send().await.unwrap();
    assert_eq!(bad.status(), 303);
}

#[tokio::test]
async fn network_listener_without_password_keeps_dashboard_off() {
    let (up, _) = common::start_upstream().await;
    let rig = common::start_router(&format!("[server]\nhost = \"0.0.0.0\"\n{CONFIG}"), &up).await;
    let resp = client().get(format!("{}/admin", rig.url)).send().await.unwrap();
    assert_eq!(resp.status(), 403);
    assert!(resp.text().await.unwrap().contains("Dashboard is off"));
}

#[tokio::test]
async fn quota_tracker_reads_credit_packs_and_renews_expired_tokens() {
    let (up, log) = common::start_upstream().await;
    let config = r#"
[[providers]]
id = "cbai"
kind = "codebuddy-intl"
base_url = "{UP}/v2"
models = ["glm-5.2"]

  [[providers.accounts]]
  name = "fresh"
  api_key = "ok-1"

  [[providers.accounts]]
  name = "stale"
  api_key = "expired"
  refresh_token = "r-good"

  [[providers.accounts]]
  name = "broken"
  api_key = "expired"
"#;
    let rig = common::start_router(config, &up).await;
    let html = client().get(format!("{}/admin/quota", rig.url)).send().await.unwrap().text().await.unwrap();
    assert!(html.contains("Quota Tracker"));
    assert!(html.contains("379.50"), "500 - 120.5 left on a pack: {html}");
    assert!(html.contains("2 / 3"), "two accounts answered, one failed");
    assert!(html.contains("HTTP 401"), "the failing account shows its error");
    assert!(!html.contains("ok-renewed") && !html.contains("r-good"), "no token in the page");
    let calls = |log: &common::Log| log.lock().unwrap().iter().filter(|s| s.path.contains("billing")).count();
    let first = calls(&log);
    assert!(log.lock().unwrap().iter().any(|s| s.path.contains("refresh")), "stale token renewed");

    // A second load within ten minutes is served from the cache.
    client().get(format!("{}/admin/quota", rig.url)).send().await.unwrap();
    assert_eq!(calls(&log), first);
    // Refresh now asks again.
    let r = post(&rig.url, "/admin/quota/refresh", Some(&rig.url), "").await;
    assert_eq!(r.status(), 303);
    client().get(format!("{}/admin/quota", rig.url)).send().await.unwrap();
    assert!(calls(&log) > first);
}
