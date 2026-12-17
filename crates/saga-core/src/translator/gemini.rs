//! Wire translation for Google Gemini format.
//!
//! Converts between OpenAI Chat Completions and Gemini GenerateContent formats.

use crate::error::CoreError;
use crate::wire::openai::ChatCompletionRequest;
use serde_json::{json, Map, Value};
use std::time::{SystemTime, UNIX_EPOCH};

/// Convert an OpenAI Chat Completion request into Gemini's `generateContent` JSON body.
pub fn openai_request_to_gemini(req: &ChatCompletionRequest) -> Result<Value, CoreError> {
    let mut system_parts = Vec::new();
    let mut contents = Vec::new();

    for msg in &req.messages {
        let text = msg
            .content
            .as_ref()
            .map(|c| c.to_plain_text("\n"))
            .unwrap_or_default();

        match msg.role.as_str() {
            "system" | "developer" => {
                if !text.is_empty() {
                    system_parts.push(json!({ "text": text }));
                }
            }
            "assistant" | "model" => {
                contents.push(json!({
                    "role": "model",
                    "parts": [{ "text": text }],
                }));
            }
            _ => {
                // "user", "tool", or others default to "user"
                contents.push(json!({
                    "role": "user",
                    "parts": [{ "text": text }],
                }));
            }
        }
    }

    let mut body = Map::new();
    body.insert("contents".into(), Value::Array(contents));

    if !system_parts.is_empty() {
        body.insert(
            "systemInstruction".into(),
            json!({
                "parts": system_parts
            }),
        );
    }

    let mut generation_config = Map::new();
    if let Some(temp) = req.temperature {
        generation_config.insert("temperature".into(), json!(temp));
    }
    if let Some(max_tokens) = req.requested_max_tokens() {
        generation_config.insert("maxOutputTokens".into(), json!(max_tokens));
    }
    if let Some(top_p) = req.top_p {
        generation_config.insert("topP".into(), json!(top_p));
    }
    if let Some(stop) = &req.stop {
        generation_config.insert("stopSequences".into(), json!(stop.clone().into_vec()));
    }

    if !generation_config.is_empty() {
        body.insert(
            "generationConfig".into(),
            Value::Object(generation_config),
        );
    }

    Ok(Value::Object(body))
}

/// Convert a Gemini `generateContent` response JSON into an OpenAI `chat.completion` response.
pub fn gemini_response_to_openai(
    gemini_resp: &Value,
    model: &str,
) -> Result<Value, CoreError> {
    let candidate = gemini_resp
        .get("candidates")
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first());

    let candidate_text = candidate
        .and_then(|c| c.get("content"))
        .and_then(|cnt| cnt.get("parts"))
        .and_then(|p| p.as_array())
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();

    let finish_reason = candidate
        .and_then(|c| c.get("finishReason"))
        .and_then(Value::as_str)
        .map(|reason| match reason {
            "STOP" => "stop",
            "MAX_TOKENS" => "length",
            "SAFETY" | "RECITATION" => "content_filter",
            other => other,
        })
        .unwrap_or("stop");

    let usage_metadata = gemini_resp.get("usageMetadata");
    let prompt_tokens = usage_metadata
        .and_then(|u| u.get("promptTokenCount"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let completion_tokens = usage_metadata
        .and_then(|u| u.get("candidatesTokenCount"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let total_tokens = usage_metadata
        .and_then(|u| u.get("totalTokenCount"))
        .and_then(Value::as_i64)
        .unwrap_or(prompt_tokens + completion_tokens);

    let created = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let id = format!("chatcmpl-{}", uuid::Uuid::new_v4().to_string().replace('-', "")[..24].to_string());

    Ok(json!({
        "id": id,
        "object": "chat.completion",
        "created": created,
        "model": model,
        "choices": [
            {
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": candidate_text,
                },
                "finish_reason": finish_reason,
            }
        ],
        "usage": {
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "total_tokens": total_tokens,
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::openai::{ChatMessage, MessageContent};

    #[test]
    fn test_openai_to_gemini_request() {
        let req = ChatCompletionRequest {
            model: "gemini-1.5-pro".into(),
            messages: vec![
                ChatMessage {
                    role: "system".into(),
                    content: Some(MessageContent::Text("Be concise.".into())),
                    name: None,
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                    extra: Map::new(),
                },
                ChatMessage {
                    role: "user".into(),
                    content: Some(MessageContent::Text("Hello world".into())),
                    name: None,
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                    extra: Map::new(),
                },
                ChatMessage {
                    role: "assistant".into(),
                    content: Some(MessageContent::Text("Greetings!".into())),
                    name: None,
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                    extra: Map::new(),
                },
            ],
            max_tokens: Some(150),
            max_completion_tokens: None,
            temperature: Some(0.7),
            top_p: Some(0.95),
            n: None,
            stream: None,
            stream_options: None,
            stop: None,
            tools: None,
            tool_choice: None,
            parallel_tool_calls: None,
            presence_penalty: None,
            frequency_penalty: None,
            user: None,
            response_format: None,
            seed: None,
            extra: Map::new(),
        };

        let gemini_val = openai_request_to_gemini(&req).unwrap();
        assert_eq!(
            gemini_val["systemInstruction"]["parts"][0]["text"],
            "Be concise."
        );
        let contents = gemini_val["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 2);
        assert_eq!(contents[0]["role"], "user");
        assert_eq!(contents[0]["parts"][0]["text"], "Hello world");
        assert_eq!(contents[1]["role"], "model");
        assert_eq!(contents[1]["parts"][0]["text"], "Greetings!");

        let temp = gemini_val["generationConfig"]["temperature"].as_f64().unwrap();
        assert!((temp - 0.7).abs() < 1e-5);
        assert_eq!(gemini_val["generationConfig"]["maxOutputTokens"], 150);
        let top_p = gemini_val["generationConfig"]["topP"].as_f64().unwrap();
        assert!((top_p - 0.95).abs() < 1e-5);
    }

    #[test]
    fn test_gemini_to_openai_response() {
        let gemini_resp = json!({
            "candidates": [
                {
                    "content": {
                        "parts": [
                            { "text": "This is a response from Gemini." }
                        ],
                        "role": "model"
                    },
                    "finishReason": "STOP",
                    "index": 0
                }
            ],
            "usageMetadata": {
                "promptTokenCount": 10,
                "candidatesTokenCount": 20,
                "totalTokenCount": 30
            }
        });

        let openai_resp = gemini_response_to_openai(&gemini_resp, "google/gemini-1.5-pro").unwrap();
        assert_eq!(openai_resp["object"], "chat.completion");
        assert_eq!(openai_resp["model"], "google/gemini-1.5-pro");
        assert_eq!(
            openai_resp["choices"][0]["message"]["content"],
            "This is a response from Gemini."
        );
        assert_eq!(openai_resp["choices"][0]["finish_reason"], "stop");
        assert_eq!(openai_resp["usage"]["prompt_tokens"], 10);
        assert_eq!(openai_resp["usage"]["completion_tokens"], 20);
        assert_eq!(openai_resp["usage"]["total_tokens"], 30);
    }
}
