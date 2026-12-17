mod common;

use common::{start_router, start_upstream};
use futures::StreamExt;
use serde_json::{json, Value};

const TWO_ACCOUNTS: &str = r#"
[[providers]]
id = "lyber"
base_url = "{UP}/v1"
models = ["m1", { id = "fast", upstream = "m1-turbo" }]
  [[providers.accounts]]
  name = "first"
  api_key = "FIRST"
  priority = 1
  [[providers.accounts]]
  name = "second"
  api_key = "ok"
  priority = 2

[[providers]]
id = "river"
base_url = "{UP}/v1"
models = ["r1"]
  [[providers.accounts]]
  name = "only"
  api_key = "ok"

[[combos]]
name = "smart"
models = ["lyber/m1", "river/r1"]
"#;

fn with_first(token: &str) -> String {
    TWO_ACCOUNTS.replace("FIRST", token)
}

#[tokio::test]
async fn api_key_is_required_and_checked() {
    let (up, _) = start_upstream().await;
    let rig = start_router(&with_first("ok"), &up).await;
    let url = format!("{}/v1/chat/completions", rig.url);
    let body = json!({"model": "lyber/m1", "messages": []});

    let r = rig.client.post(&url).json(&body).send().await.unwrap();
    assert_eq!(r.status(), 401);
    let r = rig.client.post(&url).bearer_auth("saga_nope").json(&body).send().await.unwrap();
    assert_eq!(r.status(), 401);
    let r = rig.client.get(format!("{}/v1/models", rig.url)).send().await.unwrap();
    assert_eq!(r.status(), 401);
    let r = rig.client.post(&url).header("x-api-key", &rig.key).json(&body).send().await.unwrap();
    assert_eq!(r.status(), 200);

    rig.store.revoke_key("test", 2).unwrap();
    let r = rig.client.post(&url).bearer_auth(&rig.key).json(&body).send().await.unwrap();
    assert_eq!(r.status(), 401, "revoked keys stop working without a restart");

    let r = rig.client.get(format!("{}/health", rig.url)).send().await.unwrap();
    assert_eq!(r.status(), 200, "health needs no key");
}

#[tokio::test]
async fn lists_models_and_combos() {
    let (up, _) = start_upstream().await;
    let rig = start_router(&with_first("ok"), &up).await;
    let r = rig.client.get(format!("{}/v1/models", rig.url)).bearer_auth(&rig.key).send().await.unwrap();
    let v: Value = r.json().await.unwrap();
    let ids: Vec<&str> = v["data"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["lyber/m1", "lyber/fast", "river/r1", "smart"]);
}

#[tokio::test]
async fn json_passthrough_rewrites_model_and_keeps_fields() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&with_first("ok"), &up).await;
    let r = rig
        .chat(json!({"model": "lyber/fast", "messages": [{"role": "user", "content": "x"}], "temperature": 0.3, "tools": [{"type": "function", "function": {"name": "f"}}]}))
        .await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["choices"][0]["message"]["content"], "hi from ok");
    let seen = log.lock().unwrap()[0].clone();
    assert_eq!(seen.path, "/v1/chat/completions");
    assert_eq!(seen.body["model"], "m1-turbo");
    assert_eq!(seen.body["temperature"], 0.3);
    assert_eq!(seen.body["tools"][0]["function"]["name"], "f");
    assert_eq!(seen.body["stream"], false);
    assert!(seen.headers.get("x-forwarded-for").is_none());

    rig.settle().await;
    let usage = rig.store.usage_since("2000-01-01").unwrap();
    assert_eq!((usage[0].requests, usage[0].prompt_tokens, usage[0].completion_tokens), (1, 5, 3));
}

#[tokio::test]
async fn streaming_passes_through_and_records_usage() {
    let (up, _) = start_upstream().await;
    let rig = start_router(&with_first("ok"), &up).await;
    let r = rig.chat(json!({"model": "lyber/m1", "stream": true, "messages": []})).await;
    assert_eq!(r.status(), 200);
    assert!(r.headers()["content-type"].to_str().unwrap().starts_with("text/event-stream"));
    let mut body = String::new();
    let mut s = r.bytes_stream();
    while let Some(chunk) = s.next().await {
        body.push_str(std::str::from_utf8(&chunk.unwrap()).unwrap());
    }
    assert!(body.contains("\"Hel\""));
    assert!(body.trim_end().ends_with("data: [DONE]"));
    rig.settle().await;
    let usage = rig.store.usage_since("2000-01-01").unwrap();
    assert_eq!((usage[0].prompt_tokens, usage[0].completion_tokens), (11, 2));
}

#[tokio::test]
async fn rate_limited_account_falls_back_and_rests() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&with_first("rl"), &up).await;

    let r = rig.chat(json!({"model": "lyber/m1", "messages": []})).await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["choices"][0]["message"]["content"], "hi from ok");
    let tokens: Vec<String> = log.lock().unwrap().iter().map(|s| s.token.clone()).collect();
    assert_eq!(tokens, vec!["rl", "ok"]);

    // The limited account rests: the next request goes straight to the second.
    rig.chat(json!({"model": "lyber/m1", "messages": []})).await;
    let tokens: Vec<String> = log.lock().unwrap().iter().map(|s| s.token.clone()).collect();
    assert_eq!(tokens, vec!["rl", "ok", "ok"]);

    rig.settle().await;
    let cds = rig.store.load_cooldowns(0).unwrap();
    assert_eq!(cds.len(), 1);
    assert_eq!((cds[0].account.as_str(), cds[0].model.as_str(), cds[0].backoff_level), ("first", "m1", 1));
    let usage = rig.store.usage_since("2000-01-01").unwrap();
    let errors: i64 = usage.iter().map(|u| u.errors).sum();
    assert_eq!(errors, 1);
}

#[tokio::test]
async fn auth_failure_rests_the_whole_account() {
    let (up, _) = start_upstream().await;
    let rig = start_router(&with_first("dead"), &up).await;
    assert_eq!(rig.chat(json!({"model": "lyber/m1", "messages": []})).await.status(), 200);
    let now = saga_core::time::now_ms();
    assert!(rig.state.health.resting_until("lyber", "first", "some-other-model", now).is_some());
}

#[tokio::test]
async fn client_errors_are_returned_without_fallback() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&with_first("bad"), &up).await;
    let r = rig.chat(json!({"model": "lyber/m1", "messages": []})).await;
    assert_eq!(r.status(), 400);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["error"]["message"], "context_length_exceeded");
    assert_eq!(log.lock().unwrap().len(), 1, "another account would fail the same way");
    rig.settle().await;
    assert!(rig.store.load_cooldowns(0).unwrap().is_empty());
}

#[tokio::test]
async fn combo_moves_to_the_next_model() {
    let (up, log) = start_upstream().await;
    let cfg = with_first("boom").replace("api_key = \"ok\"\n  priority = 2", "api_key = \"boom\"\n  priority = 2");
    let rig = start_router(&cfg, &up).await;
    let r = rig.chat(json!({"model": "smart", "messages": []})).await;
    assert_eq!(r.status(), 200);
    let models: Vec<String> = log.lock().unwrap().iter().map(|s| s.body["model"].as_str().unwrap().to_string()).collect();
    assert_eq!(models, vec!["m1", "m1", "r1"]);
}

#[tokio::test]
async fn everything_resting_answers_429_with_retry_after() {
    let (up, _) = start_upstream().await;
    let cfg = r#"
[[providers]]
id = "solo"
base_url = "{UP}/v1"
  [[providers.accounts]]
  name = "a"
  api_key = "rl"
"#;
    let rig = start_router(cfg, &up).await;
    let r = rig.chat(json!({"model": "solo/x", "messages": []})).await;
    assert_eq!(r.status(), 429, "the upstream 429 is passed on");
    let r = rig.chat(json!({"model": "solo/x", "messages": []})).await;
    assert_eq!(r.status(), 429);
    let retry: u64 = r.headers()["retry-after"].to_str().unwrap().parse().unwrap();
    assert!((1..=3).contains(&retry));
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["error"]["code"], "all_accounts_resting");
}

#[tokio::test]
async fn unknown_models_and_bad_bodies() {
    let (up, _) = start_upstream().await;
    let rig = start_router(&with_first("ok"), &up).await;
    assert_eq!(rig.chat(json!({"model": "nope/x", "messages": []})).await.status(), 404);
    assert_eq!(rig.chat(json!({"messages": []})).await.status(), 400);
    let r = rig
        .client
        .post(format!("{}/v1/chat/completions", rig.url))
        .bearer_auth(&rig.key)
        .body("not json")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
}

#[tokio::test]
async fn upstream_down_is_a_transient_failure() {
    let cfg = r#"
[[providers]]
id = "gone"
base_url = "http://127.0.0.1:9/v1"
  [[providers.accounts]]
  name = "a"
  api_key = "k"
"#;
    let rig = start_router(cfg, "").await;
    let r = rig.chat(json!({"model": "gone/x", "messages": []})).await;
    assert_eq!(r.status(), 502);
    let now = saga_core::time::now_ms();
    let until = rig.state.health.resting_until("gone", "a", "x", now).unwrap();
    assert!(until - now <= saga_core::fallback::TRANSIENT_COOLDOWN_MS as i64);
}

#[tokio::test]
async fn round_robin_spreads_requests() {
    let (up, log) = start_upstream().await;
    let cfg = r#"
[[providers]]
id = "rr"
base_url = "{UP}/v1"
strategy = "round-robin"
  [[providers.accounts]]
  name = "a"
  api_key = "ok"
  [[providers.accounts]]
  name = "b"
  api_key = "ok2"
"#;
    let rig = start_router(cfg, &up).await;
    for _ in 0..4 {
        rig.chat(json!({"model": "rr/x", "messages": []})).await;
    }
    let tokens: Vec<String> = log.lock().unwrap().iter().map(|s| s.token.clone()).collect();
    assert_eq!(tokens, vec!["ok", "ok2", "ok", "ok2"]);
}
