//! OpenAI → OpenAI normalization (pass-through).
//!
//! Upstream registers an identity translator for this pair and then patches a
//! few fields; this module does the same, deliberately staying lossless:
//!
//! - `max_completion_tokens` is mirrored into `max_tokens` for providers that
//!   only understand the older name (and vice versa) — the request is *not*
//!   rewritten in place, so a client that sent one keeps getting it echoed.
//! - `stream: false` is left absent rather than materialized as `false`, which
//!   is what upstream does (`stream = body.stream !== false` upstream of the
//!   wire).
//! - A single string `stop` is accepted as-is; no normalization to an array,
//!   because some providers 400 on the array form.
//!
//! Everything else — unknown fields, `reasoning_effort`, vendor extensions —
//! rides through the `extra` map untouched.

use serde_json::{Map, Value};

use crate::error::CoreError;
use crate::wire::openai::ChatCompletionRequest;

/// Validate + normalize a request bound for an OpenAI-compatible upstream.
///
/// Returns a `Value` (not the typed struct) because passthrough must preserve
/// the client's exact key set and ordering for byte-stable golden tests.
pub fn normalize_openai_request(
    req: &ChatCompletionRequest,
    upstream_model: &str,
) -> Result<Value, CoreError> {
    if req.messages.is_empty() {
        return Err(CoreError::InvalidRequest("messages must not be empty".into()));
    }

    let mut obj: Map<String, Value> = serde_json::to_value(req)
        .map_err(|e| CoreError::InvalidRequest(format!("request not serializable: {e}")))?
        .as_object()
        .cloned()
        .unwrap_or_default();

    obj.insert("model".into(), Value::String(upstream_model.to_string()));

    // Mirror the two max-token spellings so either upstream flavor accepts it.
    match (req.max_tokens, req.max_completion_tokens) {
        (Some(mt), None) => {
            obj.insert("max_completion_tokens".into(), Value::from(mt));
        }
        (None, Some(mct)) => {
            obj.insert("max_tokens".into(), Value::from(mct));
        }
        _ => {}
    }

    // Some gateways reject `stream_options` when `stream` is absent/false.
    if !req.wants_stream() {
        obj.remove("stream_options");
    }

    // Drop empty tool arrays: several providers treat `tools: []` as a schema
    // error rather than "no tools".
    if obj
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|t| t.is_empty())
    {
        obj.remove("tools");
        obj.remove("tool_choice");
    }

    Ok(Value::Object(obj))
}

/// Normalize an OpenAI *response* before handing it to the client.
///
/// Only the `model` echo is rewritten (to the model string the client asked
/// for, not the upstream id), matching upstream's response patch. The rest of
/// the body is forwarded verbatim.
pub fn normalize_openai_response(mut body: Value, client_model: &str) -> Value {
    if let Some(obj) = body.as_object_mut() {
        if obj.contains_key("model") {
            obj.insert("model".into(), Value::String(client_model.to_string()));
        }
    }
    body
}

/// Normalize a single upstream OpenAI stream chunk in place.
///
/// Returns `false` when the chunk should be dropped: an empty `choices` array
/// with no `usage` carries nothing, and forwarding it confuses clients that
/// assume the first chunk contains the role delta.
pub fn normalize_openai_chunk(chunk: &mut Value, client_model: &str) -> bool {
    let Some(obj) = chunk.as_object_mut() else {
        return false;
    };
    if obj.contains_key("model") {
        obj.insert("model".into(), Value::String(client_model.to_string()));
    }
    if let Some(choices) = obj.get("choices").and_then(Value::as_array) {
        if choices.is_empty() && !obj.contains_key("usage") {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn req(v: Value) -> ChatCompletionRequest {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn model_is_replaced_with_upstream_id() {
        let r = req(json!({"model":"openai/gpt-4o","messages":[{"role":"user","content":"hi"}]}));
        let out = normalize_openai_request(&r, "gpt-4o").unwrap();
        assert_eq!(out["model"], "gpt-4o");
        assert_eq!(out["messages"][0]["content"], "hi");
    }

    #[test]
    fn max_token_spellings_are_mirrored() {
        let a = req(json!({
            "model":"m","max_tokens":100,
            "messages":[{"role":"user","content":"x"}]
        }));
        let out = normalize_openai_request(&a, "m").unwrap();
        assert_eq!(out["max_tokens"], 100);
        assert_eq!(out["max_completion_tokens"], 100);

        let b = req(json!({
            "model":"m","max_completion_tokens":200,
            "messages":[{"role":"user","content":"x"}]
        }));
        let out = normalize_openai_request(&b, "m").unwrap();
        assert_eq!(out["max_tokens"], 200);
    }

    #[test]
    fn stream_options_dropped_for_non_streaming() {
        let r = req(json!({
            "model":"m","stream":false,
            "stream_options":{"include_usage":true},
            "messages":[{"role":"user","content":"x"}]
        }));
        let out = normalize_openai_request(&r, "m").unwrap();
        assert!(out.get("stream_options").is_none());
    }

    #[test]
    fn empty_tools_are_removed() {
        let r = req(json!({
            "model":"m","tools":[],
            "messages":[{"role":"user","content":"x"}]
        }));
        let out = normalize_openai_request(&r, "m").unwrap();
        assert!(out.get("tools").is_none());
    }

    #[test]
    fn unknown_fields_survive() {
        let r = req(json!({
            "model":"m",
            "messages":[{"role":"user","content":"x"}],
            "reasoning_effort":"high",
            "vendor":{"a":1}
        }));
        let out = normalize_openai_request(&r, "m").unwrap();
        assert_eq!(out["reasoning_effort"], "high");
        assert_eq!(out["vendor"]["a"], 1);
    }

    #[test]
    fn response_model_is_echoed_back() {
        let body = json!({"id":"x","model":"gpt-4o-2024","choices":[]});
        let out = normalize_openai_response(body, "openai/gpt-4o");
        assert_eq!(out["model"], "openai/gpt-4o");
    }

    #[test]
    fn empty_choice_chunk_is_dropped_but_usage_chunk_is_kept() {
        let mut empty = json!({"id":"x","model":"m","choices":[]});
        assert!(!normalize_openai_chunk(&mut empty, "m"));

        let mut usage_only = json!({"id":"x","model":"m","choices":[],"usage":{"total_tokens":1}});
        assert!(normalize_openai_chunk(&mut usage_only, "m"));
    }
}
