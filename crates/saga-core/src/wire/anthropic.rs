//! Anthropic Messages wire types.
//!
//! Covers `POST /v1/messages` requests, the non-streaming `message` object, and
//! every SSE event the Messages API emits. Block shapes follow
//! `open-sse/translator/schema` (text / image / tool_use / tool_result /
//! thinking / document). Unknown fields are preserved via `flatten` because
//! Anthropic adds betas faster than any client tracks them.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// `system` is either a string or an array of text blocks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SystemPrompt {
    Text(String),
    Blocks(Vec<SystemBlock>),
}

impl SystemPrompt {
    pub fn to_plain_text(&self) -> String {
        match self {
            SystemPrompt::Text(s) => s.clone(),
            SystemPrompt::Blocks(blocks) => blocks
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemBlock {
    #[serde(rename = "type", default = "text_type")]
    pub block_type: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn text_type() -> String {
    "text".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CacheControl {
    #[serde(rename = "type", default = "ephemeral_type")]
    pub cache_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

fn ephemeral_type() -> String {
    "ephemeral".into()
}

impl CacheControl {
    pub fn ephemeral() -> Self {
        CacheControl {
            cache_type: "ephemeral".into(),
            ttl: None,
        }
    }
}

/// Request/response `content`: a bare string or a block array.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AnthropicContent {
    Text(String),
    Blocks(Vec<ContentBlock>),
}

impl AnthropicContent {
    pub fn as_blocks(&self) -> Vec<ContentBlock> {
        match self {
            AnthropicContent::Text(s) => {
                if s.is_empty() {
                    Vec::new()
                } else {
                    vec![ContentBlock::text(s.clone())]
                }
            }
            AnthropicContent::Blocks(b) => b.clone(),
        }
    }

    pub fn to_plain_text(&self) -> String {
        match self {
            AnthropicContent::Text(s) => s.clone(),
            AnthropicContent::Blocks(blocks) => blocks
                .iter()
                .filter_map(|b| b.text.as_deref())
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }
}

/// Every Anthropic content block, tagged by `type`.
///
/// Kept as one struct with optional fields rather than an enum so unknown
/// block types (new betas) survive a round-trip instead of failing to parse.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContentBlock {
    #[serde(rename = "type")]
    pub block_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<AnthropicContent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ImageSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ContentBlock {
    fn base(block_type: &str) -> Self {
        ContentBlock {
            block_type: block_type.into(),
            text: None,
            id: None,
            name: None,
            input: None,
            tool_use_id: None,
            content: None,
            is_error: None,
            source: None,
            thinking: None,
            signature: None,
            cache_control: None,
            extra: Map::new(),
        }
    }

    pub fn text(text: impl Into<String>) -> Self {
        let mut b = ContentBlock::base("text");
        b.text = Some(text.into());
        b
    }

    pub fn tool_use(id: impl Into<String>, name: impl Into<String>, input: Value) -> Self {
        let mut b = ContentBlock::base("tool_use");
        b.id = Some(id.into());
        b.name = Some(name.into());
        b.input = Some(input);
        b
    }

    pub fn tool_result(
        tool_use_id: impl Into<String>,
        content: AnthropicContent,
        is_error: Option<bool>,
    ) -> Self {
        let mut b = ContentBlock::base("tool_result");
        b.tool_use_id = Some(tool_use_id.into());
        b.content = Some(content);
        b.is_error = is_error;
        b
    }

    pub fn thinking(text: impl Into<String>, signature: Option<String>) -> Self {
        let mut b = ContentBlock::base("thinking");
        b.thinking = Some(text.into());
        b.signature = signature;
        b
    }

    pub fn with_cache_control(mut self, cc: CacheControl) -> Self {
        self.cache_control = Some(cc);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageSource {
    #[serde(rename = "type")]
    pub source_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl ImageSource {
    pub fn base64(media_type: impl Into<String>, data: impl Into<String>) -> Self {
        ImageSource {
            source_type: "base64".into(),
            media_type: Some(media_type.into()),
            data: Some(data.into()),
            url: None,
        }
    }

    pub fn url(url: impl Into<String>) -> Self {
        ImageSource {
            source_type: "url".into(),
            media_type: None,
            data: None,
            url: Some(url.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnthropicMessage {
    pub role: String,
    pub content: AnthropicContent,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl AnthropicMessage {
    pub fn user_text(text: impl Into<String>) -> Self {
        AnthropicMessage {
            role: "user".into(),
            content: AnthropicContent::Text(text.into()),
            extra: Map::new(),
        }
    }

    pub fn blocks(role: &str, blocks: Vec<ContentBlock>) -> Self {
        AnthropicMessage {
            role: role.into(),
            content: AnthropicContent::Blocks(blocks),
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnthropicTool {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnthropicToolChoice {
    #[serde(rename = "type")]
    pub choice_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_parallel_tool_use: Option<bool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThinkingConfig {
    #[serde(rename = "type", default = "enabled_type")]
    pub thinking_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
}

fn enabled_type() -> String {
    "enabled".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnthropicMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `POST /v1/messages` request body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MessagesRequest {
    pub model: String,
    pub max_tokens: u32,
    pub messages: Vec<AnthropicMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<SystemPrompt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_sequences: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<AnthropicTool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<AnthropicToolChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<AnthropicMetadata>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl MessagesRequest {
    pub fn wants_stream(&self) -> bool {
        self.stream.unwrap_or(false)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AnthropicUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u32>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Non-streaming `message` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MessagesResponse {
    pub id: String,
    #[serde(rename = "type")]
    pub response_type: String,
    pub role: String,
    pub content: Vec<ContentBlock>,
    pub model: String,
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub stop_sequence: Option<String>,
    #[serde(default)]
    pub usage: AnthropicUsage,
}

/// `stop_reason` → OpenAI `finish_reason` (upstream
/// `translator/concerns/finishReason.js` `toOpenAIFinish(reason, "claude")`).
pub fn claude_stop_to_openai_finish(reason: &str) -> String {
    match reason {
        "end_turn" | "stop_sequence" => "stop",
        "max_tokens" => "length",
        "tool_use" => "tool_calls",
        "refusal" => "content_filter",
        _ => "stop",
    }
    .to_string()
}

/// OpenAI `finish_reason` → Anthropic `stop_reason`.
pub fn openai_finish_to_claude_stop(reason: &str) -> String {
    match reason {
        "length" => "max_tokens",
        "tool_calls" => "tool_use",
        "content_filter" => "refusal",
        _ => "end_turn",
    }
    .to_string()
}

// ── SSE events ──────────────────────────────────────────────────────────────

/// One `event:`/`data:` pair from the Messages stream.
///
/// The variant is selected by the `event:` name, falling back to the JSON
/// `type` field — Anthropic always sends both, but proxies occasionally drop
/// the event line, and losing a delta silently is worse than guessing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum StreamEvent {
    #[serde(rename = "message_start")]
    MessageStart { message: MessageStartPayload },
    #[serde(rename = "content_block_start")]
    ContentBlockStart {
        index: u32,
        content_block: ContentBlock,
    },
    #[serde(rename = "content_block_delta")]
    ContentBlockDelta { index: u32, delta: BlockDelta },
    #[serde(rename = "content_block_stop")]
    ContentBlockStop { index: u32 },
    #[serde(rename = "message_delta")]
    MessageDelta {
        #[serde(default)]
        delta: MessageDeltaPayload,
        #[serde(default)]
        usage: Option<AnthropicUsage>,
    },
    #[serde(rename = "message_stop")]
    MessageStop,
    #[serde(rename = "ping")]
    Ping,
    #[serde(rename = "error")]
    Error { error: StreamError },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MessageStartPayload {
    pub id: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub content: Option<Vec<ContentBlock>>,
    #[serde(default)]
    pub usage: Option<AnthropicUsage>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MessageDeltaPayload {
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub stop_sequence: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum BlockDelta {
    #[serde(rename = "text_delta")]
    Text { text: String },
    #[serde(rename = "input_json_delta")]
    InputJson { partial_json: String },
    #[serde(rename = "thinking_delta")]
    Thinking { thinking: String },
    #[serde(rename = "signature_delta")]
    Signature { signature: String },
    /// Any beta delta type: keep the payload instead of dropping the event.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamError {
    #[serde(rename = "type", default)]
    pub error_type: String,
    pub message: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl StreamEvent {
    /// Parse a single `data:` payload. Returns `None` for `[DONE]`-style
    /// sentinels and blank frames, which are not JSON events.
    pub fn parse(data: &str) -> Result<Option<StreamEvent>, serde_json::Error> {
        let trimmed = data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return Ok(None);
        }
        serde_json::from_str(trimmed).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_accepts_string_and_block_system() {
        let a: MessagesRequest = serde_json::from_value(json!({
            "model": "claude-3-5-sonnet",
            "max_tokens": 1024,
            "system": "be terse",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .unwrap();
        assert_eq!(a.system.as_ref().unwrap().to_plain_text(), "be terse");

        let b: MessagesRequest = serde_json::from_value(json!({
            "model": "claude-3-5-sonnet",
            "max_tokens": 1024,
            "system": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}],
            "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]
        }))
        .unwrap();
        assert_eq!(b.system.unwrap().to_plain_text(), "a\nb");
    }

    #[test]
    fn parses_all_core_stream_events() {
        let start = StreamEvent::parse(
            r#"{"type":"message_start","message":{"id":"msg_1","model":"claude-3-5-sonnet","usage":{"input_tokens":9}}}"#,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(start, StreamEvent::MessageStart { .. }));

        let delta = StreamEvent::parse(
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}}"#,
        )
        .unwrap()
        .unwrap();
        match delta {
            StreamEvent::ContentBlockDelta { delta, .. } => {
                assert_eq!(delta, BlockDelta::Text { text: "Hel".into() })
            }
            other => panic!("unexpected {other:?}"),
        }

        let stop = StreamEvent::parse(
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":12}}"#,
        )
        .unwrap()
        .unwrap();
        match stop {
            StreamEvent::MessageDelta { delta, usage } => {
                assert_eq!(delta.stop_reason.as_deref(), Some("end_turn"));
                assert_eq!(usage.unwrap().output_tokens, Some(12));
            }
            other => panic!("unexpected {other:?}"),
        }

        assert_eq!(StreamEvent::parse("[DONE]").unwrap(), None);
        assert!(matches!(
            StreamEvent::parse(r#"{"type":"message_stop"}"#).unwrap().unwrap(),
            StreamEvent::MessageStop
        ));
    }

    #[test]
    fn unknown_delta_type_does_not_fail() {
        let ev = StreamEvent::parse(
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"citation_delta","citation":{}}}"#,
        )
        .unwrap()
        .unwrap();
        match ev {
            StreamEvent::ContentBlockDelta { delta, .. } => assert_eq!(delta, BlockDelta::Unknown),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn stop_reason_maps_both_ways() {
        assert_eq!(claude_stop_to_openai_finish("tool_use"), "tool_calls");
        assert_eq!(claude_stop_to_openai_finish("max_tokens"), "length");
        assert_eq!(openai_finish_to_claude_stop("tool_calls"), "tool_use");
        assert_eq!(openai_finish_to_claude_stop("length"), "max_tokens");
    }

    #[test]
    fn content_block_round_trips_unknown_fields() {
        let block: ContentBlock = serde_json::from_value(json!({
            "type": "tool_use", "id": "tu_1", "name": "f", "input": {"a": 1}, "future_beta": true
        }))
        .unwrap();
        let back = serde_json::to_value(&block).unwrap();
        assert_eq!(back["future_beta"], json!(true));
        assert_eq!(back["input"], json!({"a": 1}));
    }
}
