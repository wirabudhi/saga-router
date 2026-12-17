//! OpenAI Chat Completions stream → Anthropic Messages events.
//!
//! Port of `open-sse/translator/response/openai-to-claude.js`. Used when a
//! `/v1/messages` client is routed to an OpenAI-compatible provider, so the
//! client sees the Messages event protocol regardless of upstream dialect.
//!
//! Anthropic clients are strict about the frame sequence:
//!
//! ```text
//! message_start → (content_block_start → content_block_delta* → content_block_stop)*
//!               → message_delta → message_stop
//! ```
//!
//! Blocks cannot overlap, so the state machine closes the open block before
//! opening the next one — a text block followed by a tool call yields
//! `content_block_stop(index=0)` before `content_block_start(index=1)`.

use serde_json::{json, Value};

use crate::error::CoreError;
use crate::wire::anthropic::{openai_finish_to_claude_stop, AnthropicUsage, ContentBlock};
use crate::wire::openai::Usage;

/// Renders Anthropic SSE frames from OpenAI chunk JSON.
#[derive(Debug)]
pub struct OpenAiToClaudeStream {
    message_id: String,
    model: String,
    started: bool,
    /// Index of the currently open content block.
    open_block: Option<u32>,
    next_block_index: u32,
    /// OpenAI tool-call index → Anthropic block index.
    tool_blocks: std::collections::HashMap<u32, u32>,
    thinking_open: bool,
    usage: Option<AnthropicUsage>,
    stop_reason: Option<String>,
    finished: bool,
}

impl OpenAiToClaudeStream {
    pub fn new(model: impl Into<String>) -> Self {
        OpenAiToClaudeStream {
            message_id: "msg_pending".into(),
            model: model.into(),
            started: false,
            open_block: None,
            next_block_index: 0,
            tool_blocks: std::collections::HashMap::new(),
            thinking_open: false,
            usage: None,
            stop_reason: None,
            finished: false,
        }
    }

    /// Whether the terminal `message_stop` frame has been produced.
    pub fn finished(&self) -> bool {
        self.finished
    }

    /// Parse and fold one upstream `data:` payload into Anthropic SSE frames.
    pub fn on_json(&mut self, data: &str) -> Result<Vec<String>, CoreError> {
        let trimmed = data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            // `[DONE]` closes the message if the upstream never sent a finish.
            return Ok(self.finish_if_open());
        }
        let value: Value = serde_json::from_str(trimmed)
            .map_err(|e| CoreError::Protocol(format!("unparseable OpenAI chunk: {e}")))?;
        Ok(self.on_chunk(&value))
    }

    /// Fold one parsed OpenAI chunk.
    pub fn on_chunk(&mut self, chunk: &Value) -> Vec<String> {
        let mut frames = Vec::new();

        if !self.started {
            if let Some(id) = chunk.get("id").and_then(Value::as_str) {
                self.message_id = format!("msg_{}", id.trim_start_matches("chatcmpl-"));
            }
            // The model in `message_start` is the one the *client* asked for.
            // `new()` is given that string, so the upstream chunk's id must not
            // overwrite it — clients display it and diff it against their request.
            self.started = true;
            frames.push(event(
                "message_start",
                json!({
                    "type": "message_start",
                    "message": {
                        "id": self.message_id,
                        "type": "message",
                        "role": "assistant",
                        "model": self.model,
                        "content": [],
                        "stop_reason": null,
                        "stop_sequence": null,
                        "usage": {"input_tokens": 0, "output_tokens": 0},
                    }
                }),
            ));
        }

        if let Some(usage) = chunk.get("usage").filter(|u| !u.is_null()) {
            if let Ok(parsed) = serde_json::from_value::<Usage>(usage.clone()) {
                self.usage =
                    Some(crate::translator::response_anthropic_to_openai::openai_usage_to_claude(
                        &parsed,
                    ));
            }
        }

        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|c| c.first())
        else {
            return frames;
        };
        let delta = choice.get("delta").cloned().unwrap_or(Value::Null);

        // ── reasoning ───────────────────────────────────────────────────────
        if let Some(thinking) = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            if !self.thinking_open {
                self.close_block(&mut frames);
                let index = self.next_block_index;
                self.next_block_index += 1;
                frames.push(event(
                    "content_block_start",
                    json!({
                        "type": "content_block_start",
                        "index": index,
                        "content_block": {"type": "thinking", "thinking": ""}
                    }),
                ));
                self.open_block = Some(index);
                self.thinking_open = true;
            }
            let index = self.open_block.unwrap_or(0);
            frames.push(event(
                "content_block_delta",
                json!({
                    "type": "content_block_delta",
                    "index": index,
                    "delta": {"type": "thinking_delta", "thinking": thinking}
                }),
            ));
        }

        // ── text ────────────────────────────────────────────────────────────
        if let Some(text) = delta.get("content").and_then(Value::as_str).filter(|t| !t.is_empty()) {
            if self.open_block.is_none() || self.thinking_open {
                self.close_block(&mut frames);
                let index = self.next_block_index;
                self.next_block_index += 1;
                frames.push(event(
                    "content_block_start",
                    json!({
                        "type": "content_block_start",
                        "index": index,
                        "content_block": {"type": "text", "text": ""}
                    }),
                ));
                self.open_block = Some(index);
            }
            let index = self.open_block.unwrap_or(0);
            frames.push(event(
                "content_block_delta",
                json!({
                    "type": "content_block_delta",
                    "index": index,
                    "delta": {"type": "text_delta", "text": text}
                }),
            ));
        }

        // ── tool calls ──────────────────────────────────────────────────────
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let openai_index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
                let is_new = !self.tool_blocks.contains_key(&openai_index);
                let block_index = if is_new {
                    let idx = self.next_block_index;
                    self.next_block_index += 1;
                    self.tool_blocks.insert(openai_index, idx);
                    idx
                } else {
                    self.tool_blocks[&openai_index]
                };

                if self.open_block != Some(block_index) {
                    self.close_block(&mut frames);
                    let name = call
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let id = call.get("id").and_then(Value::as_str).unwrap_or("");
                    frames.push(event(
                        "content_block_start",
                        json!({
                            "type": "content_block_start",
                            "index": block_index,
                            "content_block": {
                                "type": "tool_use",
                                "id": id,
                                "name": name,
                                "input": {}
                            }
                        }),
                    ));
                    self.open_block = Some(block_index);
                }

                if let Some(args) = call
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(Value::as_str)
                    .filter(|a| !a.is_empty())
                {
                    frames.push(event(
                        "content_block_delta",
                        json!({
                            "type": "content_block_delta",
                            "index": block_index,
                            "delta": {"type": "input_json_delta", "partial_json": args}
                        }),
                    ));
                }
            }
        }

        // ── finish ──────────────────────────────────────────────────────────
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.stop_reason = Some(openai_finish_to_claude_stop(reason));
            self.close_block(&mut frames);
            self.emit_message_delta(&mut frames);
        }

        frames
    }

    /// Emit the closing frames when the upstream stream ended without one.
    pub fn finish_if_open(&mut self) -> Vec<String> {
        if self.finished || !self.started {
            return Vec::new();
        }
        let mut frames = Vec::new();
        self.close_block(&mut frames);
        if self.stop_reason.is_none() {
            self.stop_reason = Some("end_turn".into());
        }
        self.emit_message_delta(&mut frames);
        frames
    }

    fn close_block(&mut self, frames: &mut Vec<String>) {
        if let Some(index) = self.open_block.take() {
            frames.push(event(
                "content_block_stop",
                json!({"type": "content_block_stop", "index": index}),
            ));
            self.thinking_open = false;
        }
    }

    fn emit_message_delta(&mut self, frames: &mut Vec<String>) {
        if self.finished {
            return;
        }
        let usage = self.usage.clone().unwrap_or(AnthropicUsage {
            input_tokens: Some(0),
            output_tokens: Some(0),
            ..Default::default()
        });
        frames.push(event(
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": self.stop_reason.clone().unwrap_or_else(|| "end_turn".into()),
                    "stop_sequence": null,
                },
                "usage": usage,
            }),
        ));
        frames.push(event("message_stop", json!({"type": "message_stop"})));
        self.finished = true;
    }
}

/// Render one SSE frame with both `event:` and `data:` lines, like Anthropic.
pub fn event(name: &str, payload: Value) -> String {
    format!("event: {name}\ndata: {payload}\n\n")
}

/// Anthropic-shaped error frame for a mid-stream failure.
pub fn error_event(message: &str, kind: &str) -> String {
    event(
        "error",
        json!({"type": "error", "error": {"type": kind, "message": message}}),
    )
}

/// Non-streaming: build a full Anthropic `message` from a completed OpenAI
/// response body, preserving reasoning and tool calls.
pub fn completion_to_message(body: &Value, model: &str) -> Option<Value> {
    let completion: crate::wire::openai::ChatCompletion = serde_json::from_value(body.clone()).ok()?;
    let msg = crate::translator::request_anthropic_to_openai::to_anthropic_response(&completion, model);
    serde_json::to_value(msg).ok()
}

/// Content block type for a translated tool call (helper for tests/callers).
pub fn tool_use_block(id: &str, name: &str, input: Value) -> ContentBlock {
    ContentBlock::tool_use(id, name, input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames_of(s: &mut OpenAiToClaudeStream, payload: &str) -> Vec<String> {
        s.on_json(payload).unwrap()
    }

    fn event_names(frames: &[String]) -> Vec<&str> {
        frames
            .iter()
            .filter_map(|f| f.strip_prefix("event: "))
            .map(|f| f.split('\n').next().unwrap_or(""))
            .collect()
    }

    #[test]
    fn text_stream_emits_full_event_sequence() {
        let mut s = OpenAiToClaudeStream::new("gpt-4o");
        let first = frames_of(
            &mut s,
            r#"{"id":"chatcmpl-xyz","model":"gpt-4o","choices":[{"index":0,"delta":{"role":"assistant"}}]}"#,
        );
        assert_eq!(event_names(&first), vec!["message_start"]);
        assert!(first[0].contains("\"id\":\"msg_xyz\""));

        let text = frames_of(
            &mut s,
            r#"{"id":"chatcmpl-xyz","model":"gpt-4o","choices":[{"index":0,"delta":{"content":"Hi"}}]}"#,
        );
        assert_eq!(
            event_names(&text),
            vec!["content_block_start", "content_block_delta"]
        );
        assert!(text[1].contains("\"type\":\"text_delta\""));

        let end = frames_of(
            &mut s,
            r#"{"id":"chatcmpl-xyz","model":"gpt-4o","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":4,"completion_tokens":1,"total_tokens":5}}"#,
        );
        assert_eq!(
            event_names(&end),
            vec!["content_block_stop", "message_delta", "message_stop"]
        );
        assert!(end[1].contains("\"stop_reason\":\"end_turn\""));
        assert!(end[1].contains("\"input_tokens\":4"));
        assert!(s.finished());
    }

    #[test]
    fn done_sentinel_closes_message() {
        let mut s = OpenAiToClaudeStream::new("m");
        let _ = frames_of(
            &mut s,
            r#"{"id":"chatcmpl-1","model":"m","choices":[{"index":0,"delta":{"content":"a"}}]}"#,
        );
        let end = frames_of(&mut s, "[DONE]");
        assert_eq!(
            event_names(&end),
            vec!["content_block_stop", "message_delta", "message_stop"]
        );
    }

    #[test]
    fn tool_calls_become_tool_use_blocks() {
        let mut s = OpenAiToClaudeStream::new("m");
        let _ = frames_of(
            &mut s,
            r#"{"id":"chatcmpl-1","model":"m","choices":[{"index":0,"delta":{"role":"assistant"}}]}"#,
        );
        let start = frames_of(
            &mut s,
            r#"{"id":"chatcmpl-1","model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"Read","arguments":""}}]}}]}"#,
        );
        assert_eq!(event_names(&start), vec!["content_block_start"]);
        assert!(start[0].contains("\"type\":\"tool_use\""));
        assert!(start[0].contains("\"name\":\"Read\""));

        let args = frames_of(
            &mut s,
            r#"{"id":"chatcmpl-1","model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":\"a\"}"}}]}}]}"#,
        );
        assert_eq!(event_names(&args), vec!["content_block_delta"]);
        assert!(args[0].contains("input_json_delta"));

        let end = frames_of(
            &mut s,
            r#"{"id":"chatcmpl-1","model":"m","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
        );
        assert!(end[1].contains("\"stop_reason\":\"tool_use\""));
    }

    #[test]
    fn text_then_tool_closes_previous_block() {
        let mut s = OpenAiToClaudeStream::new("m");
        let _ = frames_of(
            &mut s,
            r#"{"id":"chatcmpl-1","model":"m","choices":[{"index":0,"delta":{"content":"thinking out loud"}}]}"#,
        );
        let frames = frames_of(
            &mut s,
            r#"{"id":"chatcmpl-1","model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"F","arguments":"{}"}}]}}]}"#,
        );
        let names = event_names(&frames);
        assert_eq!(names[0], "content_block_stop");
        assert_eq!(names[1], "content_block_start");
        // Indices must advance, never reuse 0.
        assert!(frames[1].contains("\"index\":1"));
    }

    #[test]
    fn reasoning_content_becomes_thinking_block() {
        let mut s = OpenAiToClaudeStream::new("m");
        let _ = frames_of(
            &mut s,
            r#"{"id":"chatcmpl-1","model":"m","choices":[{"index":0,"delta":{"role":"assistant"}}]}"#,
        );
        let frames = frames_of(
            &mut s,
            r#"{"id":"chatcmpl-1","model":"m","choices":[{"index":0,"delta":{"reasoning_content":"hmm"}}]}"#,
        );
        assert_eq!(
            event_names(&frames),
            vec!["content_block_start", "content_block_delta"]
        );
        assert!(frames[0].contains("\"type\":\"thinking\""));
        assert!(frames[1].contains("thinking_delta"));
    }

    #[test]
    fn empty_chunk_before_start_is_tolerated() {
        let mut s = OpenAiToClaudeStream::new("m");
        let frames = frames_of(&mut s, r#"{"choices":[]}"#);
        // message_start still emitted once, no deltas.
        assert_eq!(event_names(&frames), vec!["message_start"]);
    }

    #[test]
    fn malformed_json_is_protocol_error() {
        let mut s = OpenAiToClaudeStream::new("m");
        assert!(s.on_json("{oops").is_err());
    }

    #[test]
    fn error_event_shape() {
        let f = error_event("boom", "api_error");
        assert!(f.starts_with("event: error\n"));
        assert!(f.contains("\"message\":\"boom\""));
    }
}
