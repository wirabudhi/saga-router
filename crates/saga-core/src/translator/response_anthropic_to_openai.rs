//! Anthropic Messages → OpenAI Chat Completions.
//!
//! Two entry points, sharing one state machine:
//! - [`ClaudeToOpenAiStream`] folds SSE events into OpenAI chunks (port of
//!   `open-sse/translator/response/claude-to-openai.js`).
//! - [`to_openai_completion`] converts a whole `message` object (non-streaming).
//!
//! State the stream needs (upstream keeps the same fields in `state`):
//! - message id / model, taken from `message_start` so every chunk carries the
//!   upstream's own id rather than a locally minted one
//! - a tool-call index map: Anthropic numbers content blocks, OpenAI numbers
//!   tool calls, and a `thinking` block shifts the two out of sync
//! - token usage, split across `message_start` (input + cache) and
//!   `message_delta` (output only) — merging them wrong loses the prompt count
//!
//! `finish_reason` is emitted exactly once: on `message_delta` when it carries
//! `stop_reason`, otherwise synthesized at `message_stop`.

use std::collections::HashMap;

use crate::error::CoreError;
use crate::wire::anthropic::{
    claude_stop_to_openai_finish, AnthropicUsage, BlockDelta, ContentBlock, MessagesResponse,
    StreamEvent,
};
use crate::wire::openai::{
    ChatCompletion, ChatCompletionChunk, ChunkDelta, CompletionChoice, CompletionMessage,
    CompletionTokensDetails, FunctionCall, FunctionCallDelta, PromptTokensDetails, ToolCall,
    ToolCallDelta, Usage,
};

/// Anthropic → OpenAI stream state machine.
#[derive(Debug)]
pub struct ClaudeToOpenAiStream {
    id: String,
    created: u64,
    model: String,
    /// Anthropic content-block index → OpenAI tool-call index.
    tool_calls: HashMap<u32, ToolCallState>,
    next_tool_index: u32,
    /// `message_start`-derived prompt/cache counts, kept until the final chunk.
    usage: Option<Usage>,
    finish_reason: Option<String>,
    finish_sent: bool,
    /// Set while the current block is a built-in server tool (web search),
    /// whose deltas must not leak into client-visible content.
    server_tool_block: Option<u32>,
    /// When true, `message_start` does not overwrite `model`. The client asked
    /// for a specific model string and every response echo must match it, not
    /// the upstream's internal id (`claude-3-5-sonnet` vs
    /// `claude-3-5-sonnet-20241022`).
    model_locked: bool,
}

/// Bookkeeping for one upstream tool_use block: only the OpenAI index matters
/// after the opening chunk has been emitted.
#[derive(Debug, Clone, Copy)]
struct ToolCallState {
    index: u32,
}

impl ClaudeToOpenAiStream {
    pub fn new(model: impl Into<String>, created: u64) -> Self {
        ClaudeToOpenAiStream {
            id: "chatcmpl-pending".into(),
            created,
            model: model.into(),
            tool_calls: HashMap::new(),
            next_tool_index: 0,
            usage: None,
            finish_reason: None,
            finish_sent: false,
            server_tool_block: None,
            model_locked: false,
        }
    }

    /// Construct with the client's model string pinned as the response model.
    pub fn for_client(model: impl Into<String>, created: u64) -> Self {
        let mut state = ClaudeToOpenAiStream::new(model, created);
        state.model_locked = true;
        state
    }

    /// Chunk id to use before `message_start` arrives.
    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = id.into();
        self
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn finish_reason(&self) -> Option<&str> {
        self.finish_reason.as_deref()
    }

    /// Whether the terminal `finish_reason` chunk has been emitted.
    pub fn finish_sent(&self) -> bool {
        self.finish_sent
    }

    /// Accumulated usage, if the upstream reported any.
    pub fn usage(&self) -> Option<&Usage> {
        self.usage.as_ref()
    }

    /// Parse one `data:` payload and fold it.
    pub fn on_json(&mut self, data: &str) -> Result<Vec<ChatCompletionChunk>, CoreError> {
        match StreamEvent::parse(data) {
            Ok(Some(ev)) => Ok(self.on_event(&ev)),
            // `[DONE]` / blank frames are not events.
            Ok(None) => Ok(Vec::new()),
            Err(e) => Err(CoreError::Protocol(format!(
                "unparseable Anthropic event: {e}"
            ))),
        }
    }

    /// Fold one parsed event into zero or more OpenAI chunks.
    pub fn on_event(&mut self, event: &StreamEvent) -> Vec<ChatCompletionChunk> {
        let mut out = Vec::new();
        match event {
            StreamEvent::MessageStart { message } => {
                if !message.id.is_empty() {
                    self.id = format!("chatcmpl-{}", strip_msg_prefix(&message.id));
                }
                if !message.model.is_empty() && !self.model_locked {
                    self.model = message.model.clone();
                }
                if let Some(u) = &message.usage {
                    self.usage = Some(claude_usage_to_openai(u, 0));
                }
                out.push(self.chunk(ChunkDelta {
                    role: Some("assistant".into()),
                    ..Default::default()
                }, None));
            }

            StreamEvent::ContentBlockStart { index, content_block } => {
                match content_block.block_type.as_str() {
                    "server_tool_use" => {
                        // Built-in tool: Claude runs it server-side, nothing for
                        // the client to render.
                        self.server_tool_block = Some(*index);
                    }
                    "tool_use" => {
                        let tool_index = self.next_tool_index;
                        self.next_tool_index += 1;
                        let id = content_block.id.clone().unwrap_or_default();
                        let name = content_block.name.clone().unwrap_or_default();
                        self.tool_calls
                            .insert(*index, ToolCallState { index: tool_index });
                        out.push(self.chunk(
                            ChunkDelta {
                                tool_calls: Some(vec![ToolCallDelta {
                                    index: tool_index,
                                    id: Some(id),
                                    call_type: Some("function".into()),
                                    function: Some(FunctionCallDelta {
                                        name: Some(name),
                                        arguments: Some(String::new()),
                                    }),
                                }]),
                                ..Default::default()
                            },
                            None,
                        ));
                    }
                    _ => {}
                }
            }

            StreamEvent::ContentBlockDelta { index, delta } => {
                if self.server_tool_block == Some(*index) {
                    return out;
                }
                match delta {
                    BlockDelta::Text { text } => {
                        if !text.is_empty() {
                            out.push(self.chunk(
                                ChunkDelta {
                                    content: Some(text.clone()),
                                    ..Default::default()
                                },
                                None,
                            ));
                        }
                    }
                    BlockDelta::Thinking { thinking } => {
                        if !thinking.is_empty() {
                            // Thinking travels only in `reasoning_content`;
                            // OpenAI clients render `<think>` markers literally.
                            out.push(self.chunk(
                                ChunkDelta {
                                    reasoning_content: Some(thinking.clone()),
                                    ..Default::default()
                                },
                                None,
                            ));
                        }
                    }
                    BlockDelta::InputJson { partial_json } => {
                        if let Some(tc) = self.tool_calls.get(index) {
                            if !partial_json.is_empty() {
                                out.push(self.chunk(
                                    ChunkDelta {
                                        tool_calls: Some(vec![ToolCallDelta {
                                            index: tc.index,
                                            id: None,
                                            call_type: None,
                                            function: Some(FunctionCallDelta {
                                                name: None,
                                                arguments: Some(partial_json.clone()),
                                            }),
                                        }]),
                                        ..Default::default()
                                    },
                                    None,
                                ));
                            }
                        }
                    }
                    BlockDelta::Signature { .. } | BlockDelta::Unknown => {}
                }
            }

            StreamEvent::ContentBlockStop { index } => {
                if self.server_tool_block == Some(*index) {
                    self.server_tool_block = None;
                }
            }

            StreamEvent::MessageDelta { delta, usage } => {
                if let Some(u) = usage {
                    self.merge_delta_usage(u);
                }
                if let Some(stop) = delta.stop_reason.as_deref() {
                    self.finish_reason = Some(claude_stop_to_openai_finish(stop));
                    if stop == "refusal" {
                        if let Some(explanation) = delta
                            .extra
                            .get("stop_details")
                            .and_then(|d| d.get("explanation"))
                            .and_then(serde_json::Value::as_str)
                        {
                            out.push(self.chunk(
                                ChunkDelta {
                                    content: Some(explanation.to_string()),
                                    ..Default::default()
                                },
                                None,
                            ));
                        }
                    }
                    let mut chunk = self.chunk(ChunkDelta::default(), self.finish_reason.clone());
                    chunk.usage = self.usage.clone();
                    out.push(chunk);
                    self.finish_sent = true;
                }
            }

            StreamEvent::MessageStop => {
                if !self.finish_sent {
                    let reason = self
                        .finish_reason
                        .clone()
                        .unwrap_or_else(|| {
                            if self.tool_calls.is_empty() {
                                "stop".into()
                            } else {
                                "tool_calls".into()
                            }
                        });
                    let mut chunk = self.chunk(ChunkDelta::default(), Some(reason));
                    chunk.usage = self.usage.clone();
                    out.push(chunk);
                    self.finish_sent = true;
                }
            }

            StreamEvent::Ping => {}
            StreamEvent::Error { error } => {
                // Surfaced by the caller as a terminal error frame; the state
                // machine only records the stop reason.
                self.finish_reason = Some("stop".into());
                tracing::debug!(kind = %error.error_type, msg = %error.message, "upstream stream error");
            }
        }
        out
    }

    /// Merge `message_delta.usage` (output-only) with the prompt counts
    /// captured at `message_start`.
    fn merge_delta_usage(&mut self, delta: &AnthropicUsage) {
        let prev = self.usage.clone().unwrap_or(Usage {
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            prompt_tokens_details: None,
            completion_tokens_details: None,
        });
        let prev_input = prev
            .prompt_tokens_details
            .as_ref()
            .and_then(|d| d.cached_tokens)
            .unwrap_or(0);
        let _ = prev_input;
        let output = delta.output_tokens.unwrap_or(prev.completion_tokens);
        let merged = Usage {
            completion_tokens: output,
            total_tokens: prev.prompt_tokens + output,
            ..prev
        };
        self.usage = Some(merged);
    }

    fn chunk(&self, delta: ChunkDelta, finish_reason: Option<String>) -> ChatCompletionChunk {
        ChatCompletionChunk::new(self.id.clone(), self.created, self.model.clone())
            .with_delta(delta, finish_reason)
    }
}

fn strip_msg_prefix(id: &str) -> &str {
    id.strip_prefix("msg_").unwrap_or(id)
}

/// Anthropic usage → OpenAI usage.
///
/// `prompt_tokens` is the *full* prompt side: `input_tokens + cache_read +
/// cache_creation` (upstream `concerns/usage.js` `claude` extractor). Cache
/// counts are additionally exposed in `prompt_tokens_details` so a client that
/// prices cache reads can see them.
pub fn claude_usage_to_openai(u: &AnthropicUsage, output_fallback: u32) -> Usage {
    let input = u.input_tokens.unwrap_or(0);
    let cache_read = u.cache_read_input_tokens.unwrap_or(0);
    let cache_creation = u.cache_creation_input_tokens.unwrap_or(0);
    let output = u.output_tokens.unwrap_or(output_fallback);
    let prompt = input + cache_read + cache_creation;

    let details = if cache_read > 0 || cache_creation > 0 {
        Some(PromptTokensDetails {
            cached_tokens: (cache_read > 0).then_some(cache_read),
            cache_creation_tokens: (cache_creation > 0).then_some(cache_creation),
            extra: Default::default(),
        })
    } else {
        None
    };

    Usage {
        prompt_tokens: prompt,
        completion_tokens: output,
        total_tokens: prompt + output,
        prompt_tokens_details: details,
        completion_tokens_details: None,
    }
}

/// Non-streaming: Anthropic `message` → OpenAI `chat.completion`.
pub fn to_openai_completion(
    resp: &MessagesResponse,
    created: u64,
    requested_model: &str,
) -> ChatCompletion {
    let mut text = String::new();
    let mut thinking = String::new();
    let mut tool_calls: Vec<ToolCall> = Vec::new();

    for block in &resp.content {
        match block.block_type.as_str() {
            "text" => {
                if let Some(t) = &block.text {
                    text.push_str(t);
                }
            }
            "thinking" => {
                if let Some(t) = &block.thinking {
                    thinking.push_str(t);
                }
            }
            "tool_use" => tool_calls.push(ToolCall {
                id: block.id.clone(),
                call_type: Some("function".into()),
                function: FunctionCall {
                    name: block.name.clone().unwrap_or_default(),
                    arguments: block
                        .input
                        .as_ref()
                        .map(|i| i.to_string())
                        .unwrap_or_else(|| "{}".into()),
                },
                extra: Default::default(),
            }),
            _ => {}
        }
    }

    let finish_reason = resp
        .stop_reason
        .as_deref()
        .map(claude_stop_to_openai_finish)
        .or_else(|| Some(if tool_calls.is_empty() { "stop".into() } else { "tool_calls".into() }));

    ChatCompletion {
        id: format!("chatcmpl-{}", strip_msg_prefix(&resp.id)),
        object: "chat.completion".into(),
        created,
        model: if requested_model.is_empty() {
            resp.model.clone()
        } else {
            requested_model.to_string()
        },
        choices: vec![CompletionChoice {
            index: 0,
            message: CompletionMessage {
                role: "assistant".into(),
                content: (!text.is_empty()).then_some(text),
                tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
                reasoning_content: (!thinking.is_empty()).then_some(thinking),
                refusal: None,
                extra: Default::default(),
            },
            finish_reason,
            logprobs: None,
            extra: Default::default(),
        }],
        usage: Some(claude_usage_to_openai(&resp.usage, 0)),
        system_fingerprint: None,
    }
}

/// Build the `data: [DONE]` sentinel every OpenAI-compatible stream ends with.
pub fn done_frame() -> &'static str {
    "data: [DONE]\n\n"
}

/// Serialize one chunk as an SSE `data:` frame.
pub fn sse_frame(chunk: &ChatCompletionChunk) -> Result<String, CoreError> {
    let json = serde_json::to_string(chunk)
        .map_err(|e| CoreError::Protocol(format!("chunk serialize failed: {e}")))?;
    Ok(format!("data: {json}\n\n"))
}

/// Convert an OpenAI `finish_reason` into the Anthropic usage detail block a
/// non-streaming `/v1/messages` client expects.
pub fn openai_usage_to_claude(u: &Usage) -> AnthropicUsage {
    let cached = u
        .prompt_tokens_details
        .as_ref()
        .and_then(|d| d.cached_tokens)
        .unwrap_or(0);
    let cache_creation = u
        .prompt_tokens_details
        .as_ref()
        .and_then(|d| d.cache_creation_tokens)
        .unwrap_or(0);
    AnthropicUsage {
        input_tokens: Some(u.prompt_tokens.saturating_sub(cached + cache_creation)),
        output_tokens: Some(u.completion_tokens),
        cache_read_input_tokens: (cached > 0).then_some(cached),
        cache_creation_input_tokens: (cache_creation > 0).then_some(cache_creation),
        extra: Default::default(),
    }
}

/// Unused-content guard: OpenAI reports `reasoning_tokens` separately; keep it
/// so the Anthropic side can reconstruct `output_tokens` if it must.
pub fn reasoning_tokens(u: &Usage) -> u32 {
    u.completion_tokens_details
        .as_ref()
        .and_then(|d| d.reasoning_tokens)
        .unwrap_or(0)
}

/// Convenience: content blocks from a non-streaming response, ignoring
/// unknown block types (they carry nothing an OpenAI client can render).
pub fn renderable_text(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| b.text.as_deref())
        .collect::<Vec<_>>()
        .join("")
}

/// Marker type so downstream code can name the details struct without
/// re-importing it (keeps `saga-server` free of `saga_core::wire::openai` paths).
pub type OpenAiCompletionDetails = CompletionTokensDetails;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn feed(stream: &mut ClaudeToOpenAiStream, payload: &str) -> Vec<ChatCompletionChunk> {
        stream.on_json(payload).unwrap()
    }

    #[test]
    fn full_text_stream_matches_openai_shape() {
        let mut s = ClaudeToOpenAiStream::new("claude-3-5-sonnet", 1_700_000_000);
        let first = feed(
            &mut s,
            r#"{"type":"message_start","message":{"id":"msg_abc123","model":"claude-3-5-sonnet-20241022","usage":{"input_tokens":10,"cache_read_input_tokens":2}}}"#,
        );
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].id, "chatcmpl-abc123");
        assert_eq!(first[0].choices[0].delta.role.as_deref(), Some("assistant"));

        let d1 = feed(
            &mut s,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}}"#,
        );
        assert_eq!(d1[0].choices[0].delta.content.as_deref(), Some("Hel"));
        assert_eq!(d1[0].id, "chatcmpl-abc123");

        let _ = feed(&mut s, r#"{"type":"content_block_stop","index":0}"#);

        let d2 = feed(
            &mut s,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}"#,
        );
        assert_eq!(d2.len(), 1);
        assert_eq!(d2[0].choices[0].finish_reason.as_deref(), Some("stop"));
        let usage = d2[0].usage.as_ref().unwrap();
        assert_eq!(usage.prompt_tokens, 12);
        assert_eq!(usage.completion_tokens, 5);
        assert_eq!(usage.total_tokens, 17);

        // message_stop must not emit a second finish chunk.
        assert!(feed(&mut s, r#"{"type":"message_stop"}"#).is_empty());
        assert!(s.finish_sent());
    }

    #[test]
    fn message_stop_synthesizes_finish_when_delta_omits_it() {
        let mut s = ClaudeToOpenAiStream::new("m", 0);
        let _ = feed(
            &mut s,
            r#"{"type":"message_start","message":{"id":"msg_1","model":"m"}}"#,
        );
        let chunks = feed(&mut s, r#"{"type":"message_stop"}"#);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].choices[0].finish_reason.as_deref(), Some("stop"));
    }

    #[test]
    fn tool_use_stream_gets_monotonic_indices() {
        let mut s = ClaudeToOpenAiStream::new("m", 0);
        let _ = feed(
            &mut s,
            r#"{"type":"message_start","message":{"id":"msg_1","model":"m"}}"#,
        );
        // A thinking block occupies content index 0, so the tool block is 1 —
        // OpenAI indices must still start at 0.
        let _ = feed(
            &mut s,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
        );
        let start = feed(
            &mut s,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_9","name":"Read","input":{}}}"#,
        );
        assert_eq!(start.len(), 1);
        let tc = &start[0].choices[0].delta.tool_calls.as_ref().unwrap()[0];
        assert_eq!(tc.index, 0);
        assert_eq!(tc.id.as_deref(), Some("toolu_9"));
        assert_eq!(tc.function.as_ref().unwrap().name.as_deref(), Some("Read"));

        let args = feed(
            &mut s,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}"#,
        );
        let tc = &args[0].choices[0].delta.tool_calls.as_ref().unwrap()[0];
        assert_eq!(tc.index, 0);
        assert_eq!(
            tc.function.as_ref().unwrap().arguments.as_deref(),
            Some("{\"path\":")
        );

        let end = feed(
            &mut s,
            r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":3}}"#,
        );
        assert_eq!(end[0].choices[0].finish_reason.as_deref(), Some("tool_calls"));
    }

    #[test]
    fn thinking_deltas_go_to_reasoning_content() {
        let mut s = ClaudeToOpenAiStream::new("m", 0);
        let chunks = feed(
            &mut s,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}"#,
        );
        assert_eq!(
            chunks[0].choices[0].delta.reasoning_content.as_deref(),
            Some("hmm")
        );
        assert!(chunks[0].choices[0].delta.content.is_none());
    }

    #[test]
    fn server_tool_blocks_are_suppressed() {
        let mut s = ClaudeToOpenAiStream::new("m", 0);
        let _ = feed(
            &mut s,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"server_tool_use","id":"s1","name":"web_search"}}"#,
        );
        let out = feed(
            &mut s,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"q\":\"x\"}"}}"#,
        );
        assert!(out.is_empty());
    }

    #[test]
    fn refusal_surfaces_explanation_and_content_filter() {
        let mut s = ClaudeToOpenAiStream::new("m", 0);
        let out = feed(
            &mut s,
            r#"{"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"explanation":"blocked by policy"}}}"#,
        );
        assert_eq!(
            out[0].choices[0].delta.content.as_deref(),
            Some("blocked by policy")
        );
        assert_eq!(
            out[1].choices[0].finish_reason.as_deref(),
            Some("content_filter")
        );
    }

    #[test]
    fn cache_tokens_are_preserved_in_details() {
        let mut s = ClaudeToOpenAiStream::new("m", 0);
        let _ = feed(
            &mut s,
            r#"{"type":"message_start","message":{"id":"msg_1","model":"m","usage":{"input_tokens":100,"cache_read_input_tokens":40,"cache_creation_input_tokens":10}}}"#,
        );
        let out = feed(
            &mut s,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":7}}"#,
        );
        let usage = out[0].usage.as_ref().unwrap();
        assert_eq!(usage.prompt_tokens, 150);
        assert_eq!(usage.completion_tokens, 7);
        let details = usage.prompt_tokens_details.as_ref().unwrap();
        assert_eq!(details.cached_tokens, Some(40));
        assert_eq!(details.cache_creation_tokens, Some(10));
    }

    #[test]
    fn sse_frame_is_parseable_json_line() {
        let chunk = ChatCompletionChunk::new("chatcmpl-1", 1, "m").with_delta(
            ChunkDelta {
                content: Some("x".into()),
                ..Default::default()
            },
            None,
        );
        let frame = sse_frame(&chunk).unwrap();
        assert!(frame.starts_with("data: {"));
        assert!(frame.ends_with("\n\n"));
        let body = frame.trim_start_matches("data: ").trim();
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(v["choices"][0]["delta"]["content"], "x");
        assert_eq!(done_frame(), "data: [DONE]\n\n");
    }

    #[test]
    fn non_streaming_message_converts() {
        let resp: MessagesResponse = serde_json::from_value(json!({
            "id": "msg_77",
            "type": "message",
            "role": "assistant",
            "model": "claude-3-5-sonnet",
            "content": [
                {"type": "thinking", "thinking": "let me think"},
                {"type": "text", "text": "Hello "},
                {"type": "text", "text": "world"},
                {"type": "tool_use", "id": "tu_1", "name": "Read", "input": {"path": "a.txt"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 10, "output_tokens": 4}
        }))
        .unwrap();
        let out = to_openai_completion(&resp, 42, "claude-3-5-sonnet");
        assert_eq!(out.id, "chatcmpl-77");
        assert_eq!(out.object, "chat.completion");
        let choice = &out.choices[0];
        assert_eq!(choice.message.content.as_deref(), Some("Hello world"));
        assert_eq!(
            choice.message.reasoning_content.as_deref(),
            Some("let me think")
        );
        assert_eq!(choice.finish_reason.as_deref(), Some("tool_calls"));
        let tc = &choice.message.tool_calls.as_ref().unwrap()[0];
        assert_eq!(tc.function.name, "Read");
        assert_eq!(tc.function.arguments, "{\"path\":\"a.txt\"}");
        assert_eq!(out.usage.unwrap().total_tokens, 14);
    }

    #[test]
    fn malformed_event_is_a_protocol_error() {
        let mut s = ClaudeToOpenAiStream::new("m", 0);
        assert!(s.on_json("{not json").is_err());
        // Sentinels are ignored rather than erroring.
        assert!(s.on_json("[DONE]").unwrap().is_empty());
        assert!(s.on_json("").unwrap().is_empty());
    }
}
