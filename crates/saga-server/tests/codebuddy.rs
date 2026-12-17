mod common;

use common::{start_router, start_upstream};
use serde_json::{json, Value};

fn cfg(kind: &str, first: &str) -> String {
    format!(
        r#"
[[providers]]
id = "cb"
kind = "{kind}"
base_url = "{{UP}}/v2"
models = ["glm-5.2"]
  [[providers.accounts]]
  name = "one"
  api_key = "{first}"
  [[providers.accounts]]
  name = "two"
  api_key = "ok"
"#
    )
}

#[tokio::test]
async fn intl_is_shaped_streamed_and_folded_for_json_clients() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&cfg("codebuddy-intl", "ok"), &up).await;
    let r = rig
        .chat(json!({"model": "cb/glm-5.2", "messages": [
            {"role": "system", "content": "Be brief."},
            {"role": "user", "content": "hi"}
        ]}))
        .await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["object"], "chat.completion");
    assert_eq!(v["choices"][0]["message"]["content"], "Hello");
    assert_eq!(v["usage"]["prompt_tokens"], 11);

    let seen = log.lock().unwrap()[0].clone();
    assert_eq!(seen.path, "/v2/chat/completions");
    assert_eq!(seen.body["stream"], true);
    assert_eq!(seen.body["messages"][0]["role"], "system");
    assert_eq!(seen.body["messages"][0]["content"], "Be brief.", "client system prompt kept verbatim");
    assert_eq!(seen.body["messages"][1]["content"][0]["type"], "text");
    assert_eq!(seen.headers["x-ide-type"], "IDE");
    assert!(seen.headers.contains_key("x-request-id"));
    assert!(seen.headers.contains_key("x-conversation-id"));
}

#[tokio::test]
async fn cn_stream_gets_a_terminal_finish_reason() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&cfg("codebuddy-cn", "cn-nofinish"), &up).await;
    let r = rig.chat(json!({"model": "cb/glm-5.2", "messages": [{"role": "user", "content": "hi"}]})).await;
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["choices"][0]["message"]["content"], "ni hao");
    assert_eq!(v["choices"][0]["finish_reason"], "stop");
    let seen = log.lock().unwrap()[0].clone();
    assert_eq!(seen.headers["x-ide-type"], "CLI");
    assert_eq!(seen.body["messages"][0]["content"], "hi", "CN keeps plain string content");
}

#[tokio::test]
async fn frequency_limit_rests_the_account_until_reset() {
    let (up, log) = start_upstream().await;
    let rig = start_router(&cfg("codebuddy-intl", "cb6004"), &up).await;
    let r = rig.chat(json!({"model": "cb/glm-5.2", "messages": [{"role": "user", "content": "hi"}]})).await;
    assert_eq!(r.status(), 200, "falls back to the second account");
    let tokens: Vec<String> = log.lock().unwrap().iter().map(|s| s.token.clone()).collect();
    assert_eq!(tokens, vec!["cb6004", "ok"]);

    let now = saga_core::time::now_ms();
    let until = rig.state.health.resting_until("cb", "one", "glm-5.2", now).unwrap();
    // Reset is far in the future, so the rest is capped at 30 minutes.
    let rest = until - now;
    assert!(rest > 29 * 60_000 && rest <= 30 * 60_000, "rest {rest}ms");
    assert_eq!(rig.state.health.backoff_level("cb", "one", "glm-5.2"), 0);
}
