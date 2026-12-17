//! Request shaping and combo behaviour that follow 9router v0.6.3.
mod common;

use common::{start_router, start_upstream};
use serde_json::{json, Value};

const CONFIG: &str = r#"
[[providers]]
id = "lyber"
base_url = "{UP}/v1"
models = ["m1", "deepseek-v4-pro", "kimi-k2.6"]
  [[providers.accounts]]
  name = "a"
  api_key = "LYBER"

[[providers]]
id = "river"
base_url = "{UP}/v1"
models = ["r1", "qwen2.5-vl"]
  [[providers.accounts]]
  name = "only"
  api_key = "ok"

[[combos]]
name = "smart"
models = ["lyber/m1", "river/r1"]

[[combos]]
name = "rr"
models = ["lyber/m1", "river/r1"]
strategy = "round-robin"
sticky_limit = 2

[[combos]]
name = "eyes"
models = ["lyber/m1", "river/qwen2.5-vl"]
"#;

fn config(lyber_token: &str) -> String {
    CONFIG.replace("LYBER", lyber_token)
}

fn sent(log: &common::Log) -> Vec<Value> {
    log.lock().unwrap().iter().map(|s| s.body.clone()).collect()
}

#[tokio::test]
async fn deepseek_history_gets_reasoning_placeholder_and_effort() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&config("ok"), &up).await;
    let r = rig
        .chat(json!({"model": "lyber/deepseek-v4-pro", "reasoning_effort": "medium", "messages": [
            {"role": "user", "content": "q"},
            {"role": "assistant", "content": "a"},
            {"role": "user", "content": "q2"}
        ]}))
        .await;
    assert_eq!(r.status(), 200);
    let b = &sent(&log)[0];
    assert_eq!(b["messages"][1]["reasoning_content"], " ");
    assert_eq!(b["thinking"], json!({"type": "enabled"}));
    assert_eq!(b["reasoning_effort"], "high");
}

#[tokio::test]
async fn kimi_placeholder_only_on_tool_call_turns() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&config("ok"), &up).await;
    rig.chat(json!({"model": "lyber/kimi-k2.6", "messages": [
        {"role": "assistant", "content": "plain"},
        {"role": "assistant", "content": null, "tool_calls": [{"id": "t1", "type": "function", "function": {"name": "f", "arguments": "{}"}}]}
    ]}))
    .await;
    let b = &sent(&log)[0];
    assert!(b["messages"][0].get("reasoning_content").is_none());
    assert_eq!(b["messages"][1]["reasoning_content"], " ");
}

#[tokio::test]
async fn non_stream_requests_lose_stream_options_and_json_schema_becomes_a_prompt() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&config("ok"), &up).await;
    rig.chat(json!({"model": "lyber/m1", "stream_options": {"include_usage": true},
        "response_format": {"type": "json_schema", "json_schema": {"name": "x", "schema": {"type": "object"}}},
        "messages": [{"role": "user", "content": "q"}]}))
    .await;
    let b = &sent(&log)[0];
    assert!(b.get("stream_options").is_none());
    assert_eq!(b["response_format"], json!({"type": "json_object"}));
    assert_eq!(b["messages"][0]["role"], "system");
}

#[tokio::test]
async fn model_suffix_sets_thinking() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&config("ok"), &up).await;
    let r = rig.chat(json!({"model": "lyber/m1(max)", "messages": []})).await;
    assert_eq!(r.status(), 200);
    let b = &sent(&log)[0];
    assert_eq!(b["model"], "m1");
    assert_eq!(b["reasoning_effort"], "xhigh");
}

#[tokio::test]
async fn combo_skips_an_empty_answer() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&config("empty"), &up).await;
    let r = rig.chat(json!({"model": "smart", "messages": []})).await;
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["choices"][0]["message"]["content"], "hi from ok");
    assert_eq!(sent(&log).len(), 2);

    let r = rig.chat(json!({"model": "smart", "stream": true, "messages": []})).await;
    let text = r.text().await.unwrap();
    assert!(text.contains("Hel") && !text.contains("hmm"), "stream came from river: {text}");

    // A plain model (no combo) returns the empty answer as it is.
    let r = rig.chat(json!({"model": "lyber/m1", "messages": []})).await;
    assert_eq!(r.status(), 200);
    rig.settle().await;
    let cooldowns = rig.store.load_cooldowns(0).unwrap();
    assert!(cooldowns.is_empty(), "an empty answer does not rest the account: {cooldowns:?}");
}

#[tokio::test]
async fn round_robin_combo_rotates_with_sticky_limit() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&config("ok"), &up).await;
    for _ in 0..4 {
        rig.chat(json!({"model": "rr", "messages": []})).await;
    }
    let models: Vec<String> = sent(&log).iter().map(|b| b["model"].as_str().unwrap().to_string()).collect();
    assert_eq!(models, vec!["m1", "m1", "r1", "r1"]);
}

#[tokio::test]
async fn images_go_to_a_vision_model_first() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&config("ok"), &up).await;
    rig.chat(json!({"model": "eyes", "messages": [{"role": "user", "content": [
        {"type": "text", "text": "what is this"},
        {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}}
    ]}]}))
    .await;
    rig.chat(json!({"model": "eyes", "messages": [{"role": "user", "content": "text only"}]})).await;
    let models: Vec<String> = sent(&log).iter().map(|b| b["model"].as_str().unwrap().to_string()).collect();
    assert_eq!(models, vec!["qwen2.5-vl", "m1"]);
}
