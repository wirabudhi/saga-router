mod common;

use std::sync::Arc;

use common::{start_router, start_router_with_store, start_upstream, Log};
use serde_json::{json, Value};
use saga_store::Store;

fn cfg(token: &str, refresh: &str, expires_at: Option<&str>) -> String {
    let expires = expires_at.map(|e| format!("expires_at = \"{e}\"\n  ")).unwrap_or_default();
    format!(
        r#"
[[providers]]
id = "cbcn"
kind = "codebuddy-cn"
base_url = "{{UP}}/v2"
models = ["glm-5.2"]
  [[providers.accounts]]
  name = "one"
  api_key = "{token}"
  refresh_token = "{refresh}"
  {expires}priority = 1
  [[providers.accounts]]
  name = "two"
  api_key = "ok"
  priority = 2
"#
    )
}

fn calls(log: &Log) -> Vec<(String, String)> {
    log.lock()
        .unwrap()
        .iter()
        .map(|s| {
            let kind = if s.path.ends_with("/refresh") { "refresh" } else { "chat" };
            (kind.to_string(), s.token.clone())
        })
        .collect()
}

fn c(kind: &str, token: &str) -> (String, String) {
    (kind.to_string(), token.to_string())
}

fn ask() -> Value {
    json!({"model": "cbcn/glm-5.2", "messages": [{"role": "user", "content": "hi"}]})
}

#[tokio::test]
async fn unauthorized_token_is_renewed_and_the_same_account_retried() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&cfg("expired", "r-good", None), &up).await;

    let r = rig.chat(ask()).await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["choices"][0]["message"]["content"], "Hello");
    assert_eq!(calls(&log), vec![c("chat", "expired"), c("refresh", "r-good"), c("chat", "ok-renewed")]);

    // The refresh call carries the refresh token in a header, nothing else.
    let refresh_call = log.lock().unwrap()[1].clone();
    assert!(refresh_call.headers.get("authorization").is_none());
    assert_eq!(refresh_call.headers["x-auth-refresh-source"], "plugin");

    // No cooldown left behind; the next request uses the renewed token directly.
    let now = saga_core::time::now_ms();
    assert!(rig.state.health.resting_until("cbcn", "one", "glm-5.2", now).is_none());
    rig.chat(ask()).await;
    assert_eq!(calls(&log).last().unwrap(), &c("chat", "ok-renewed"));
    assert_eq!(calls(&log).len(), 4);

    // Renewed (and rotated) tokens are kept, tied to the configured refresh token.
    let kept = rig.store.get_token("cbcn", "one", "r-good").unwrap().unwrap();
    assert_eq!((kept.access_token.as_str(), kept.refresh_token.as_str()), ("ok-renewed", "r-good-2"));
    assert!(kept.expires_ms.unwrap() > now + 3_500_000);
}

#[tokio::test]
async fn expired_token_is_renewed_before_the_request() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&cfg("expired", "r-good", Some("2020-01-01T00:00:00Z")), &up).await;
    assert_eq!(rig.chat(ask()).await.status(), 200);
    assert_eq!(calls(&log), vec![c("refresh", "r-good"), c("chat", "ok-renewed")]);
}

#[tokio::test]
async fn concurrent_requests_share_one_refresh() {
    let (up, log) = start_upstream().await;
    let rig = Arc::new(start_router(&cfg("expired", "r-good", Some("2020-01-01T00:00:00Z")), &up).await);
    let mut tasks = Vec::new();
    for _ in 0..6 {
        let rig = rig.clone();
        tasks.push(tokio::spawn(async move { rig.chat(ask()).await.status() }));
    }
    for t in tasks {
        assert_eq!(t.await.unwrap(), 200);
    }
    let refreshes = calls(&log).iter().filter(|(k, _)| k == "refresh").count();
    assert_eq!(refreshes, 1);
}

#[tokio::test]
async fn rotated_refresh_token_is_used_next_time() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&cfg("expired", "r-short", Some("2020-01-01T00:00:00Z")), &up).await;
    rig.chat(ask()).await; // renews with r-short; the new token lives 1 s, so it is already "due"
    rig.chat(ask()).await; // renews again, now with the rotated r-rotated
    assert_eq!(
        calls(&log),
        vec![c("refresh", "r-short"), c("chat", "ok-short"), c("refresh", "r-rotated"), c("chat", "ok-rotated")]
    );
}

#[tokio::test]
async fn rejected_refresh_falls_back_to_the_next_account() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&cfg("expired", "r-revoked", None), &up).await;
    let r = rig.chat(ask()).await;
    assert_eq!(r.status(), 200);
    assert_eq!(calls(&log), vec![c("chat", "expired"), c("refresh", "r-revoked"), c("chat", "ok")]);
    let now = saga_core::time::now_ms();
    assert!(rig.state.health.resting_until("cbcn", "one", "glm-5.2", now).is_some(), "dead account rests");
}

#[tokio::test]
async fn kept_tokens_survive_a_restart_until_a_new_login() {
    let (up, log) = start_upstream().await;
    let store = Arc::new(Store::open_in_memory().unwrap());
    let rig = start_router_with_store(&cfg("expired", "r-good", None), &up, store.clone()).await;
    rig.chat(ask()).await;
    rig.state.writer.flush().await;
    let before = calls(&log).len();

    // Restart with the same config: the kept token is used, no refresh.
    let rig = start_router_with_store(&cfg("expired", "r-good", None), &up, store.clone()).await;
    rig.chat(ask()).await;
    rig.state.writer.flush().await;
    assert_eq!(calls(&log)[before..], [c("chat", "ok-renewed")]);

    // A new login in config (different refresh token) wins over kept tokens.
    let rig = start_router_with_store(&cfg("ok-fresh-login", "r-other", None), &up, store).await;
    rig.chat(ask()).await;
    assert_eq!(calls(&log).last().unwrap(), &c("chat", "ok-fresh-login"));
}
