//! Anthropic Messages → OpenAI Chat Completions.
//!
//! Port of `open-sse/translator/request/claude-to-openai.js`. This direction is
//! what makes `POST /v1/messages` work against an OpenAI-compatible provider —
//! the shape Claude Code sends, minus the Anthropic-only bits.
//!
//! Notable mappings:
//! - `system` (string or block array) becomes a leading `role:"system"` message.
//!   The `x-anthropic-billing-header` line Claude Code prepends is stripped;
//!   gateways that see it answer with a fake 429.
//! - `tool_use` blocks in an assistant turn become `tool_calls`, and each
//!   `tool_result` block becomes its own `role:"tool"` message — OpenAI wants
//!   one tool message per call, Anthropic packs several results in one turn.
//! - `tool_choice: {type:"any"}` becomes `"required"`; `{type:"tool",name}`
//!   becomes the named-function object.
//! - Every `tool_call` must be answered. A missing `role:"tool"` reply is
//!   filled with `"[No response received]"`, otherwise OpenAI rejects the turn.

use serde_json::{json, Map, Value};

use crate::error::CoreError;
use crate::wire::anthropic::{
    AnthropicContent, AnthropicToolChoice, MessagesRequest, SystemPrompt,
};
use crate::wire::openai::{
    ChatCompletionRequest, ChatMessage, ContentPart, FunctionCall, FunctionDef, MessageContent,
    NamedFunction, NamedToolChoice, StopSequence, Tool, ToolCall, ToolChoice,
};

/// Placeholder injected for an unanswered tool call (upstream
/// `fixMissingToolResponsesOpenAI`).
pub const MISSING_TOOL_RESPONSE: &str = "[No response received]";

/// Translate a Claude request into an OpenAI one.
pub fn to_openai_request(
    req: &MessagesRequest,
    model: &str,
) -> Result<ChatCompletionRequest, CoreError> {
    if req.messages.is_empty() {
        return Err(CoreError::InvalidRequest("messages must not be empty".into()));
    }

    let mut messages: Vec<ChatMessage> = Vec::new();

    if let Some(system) = &req.system {
        let text = strip_billing_header(&system.to_plain_text());
        if !text.trim().is_empty() {
            messages.push(ChatMessage::system(text));
        }
    }

    for msg in &req.messages {
        convert_message(msg, &mut messages)?;
    }

    fill_missing_tool_responses(&mut messages);

    let tools = req.tools.as_ref().filter(|t| !t.is_empty()).map(|tools| {
        tools
            .iter()
            .map(|t| Tool {
                tool_type: "function".into(),
                function: FunctionDef {
                    name: t.name.clone(),
                    description: t.description.clone().or_else(|| Some(String::new())),
                    parameters: Some(
                        t.input_schema
                            .clone()
                            .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                    ),
                    strict: None,
                    extra: Map::new(),
                },
                extra: Map::new(),
            })
            .collect::<Vec<_>>()
    });

    let tool_choice = req.tool_choice.as_ref().map(convert_tool_choice);

    // Carry reasoning knobs across so a Claude request routed to an
    // OpenAI reasoning model keeps its effort.
    let mut extra = Map::new();
    if let Some(thinking) = &req.thinking {
        if thinking.thinking_type == "enabled" {
            if let Some(budget) = thinking.budget_tokens {
                extra.insert("reasoning".into(), json!({ "max_tokens": budget }));
            }
        }
    }
    if let Some(metadata) = &req.metadata {
        if let Some(user) = &metadata.user_id {
            extra.insert("user".into(), json!(user));
        }
    }

    Ok(ChatCompletionRequest {
        model: model.to_string(),
        messages,
        max_tokens: Some(req.max_tokens),
        max_completion_tokens: None,
        temperature: req.temperature,
        top_p: req.top_p,
        n: None,
        stream: Some(req.wants_stream()),
        stream_options: None,
        stop: req.stop_sequences.clone().map(StopSequence::Many),
        tools,
        tool_choice,
        parallel_tool_calls: req
            .tool_choice
            .as_ref()
            .and_then(|tc| tc.disable_parallel_tool_use)
            .map(|disable| !disable),
        presence_penalty: None,
        frequency_penalty: None,
        user: None,
        response_format: None,
        seed: None,
        extra,
    })
}

fn convert_message(msg: &crate::wire::anthropic::AnthropicMessage, out: &mut Vec<ChatMessage>) -> Result<(), CoreError> {
    match msg.role.as_str() {
        "user" => {
            let mut text_parts: Vec<String> = Vec::new();
            let mut parts: Vec<ContentPart> = Vec::new();
            let mut tool_messages: Vec<ChatMessage> = Vec::new();
            let mut has_image = false;

            for block in msg.content.as_blocks() {
                match block.block_type.as_str() {
                    "text" => {
                        if let Some(text) = block.text {
                            if !text.is_empty() {
                                text_parts.push(text.clone());
                                parts.push(ContentPart::text(text));
                            }
                        }
                    }
                    "image" => {
                        if let Some(source) = &block.source {
                            has_image = true;
                            parts.push(ContentPart {
                                part_type: "image_url".into(),
                                text: None,
                                image_url: Some(crate::wire::openai::ImageUrl {
                                    url: image_source_to_url(source),
                                    detail: None,
                                }),
                                input_audio: None,
                                file: None,
                                extra: Map::new(),
                            });
                        }
                    }
                    "document" => {
                        if let Some(source) = &block.source {
                            has_image = true;
                            let url = image_source_to_url(source);
                            parts.push(ContentPart {
                                part_type: "file".into(),
                                text: None,
                                image_url: None,
                                input_audio: None,
                                file: Some(json!({
                                    "filename": "document.pdf",
                                    "file_data": url,
                                })),
                                extra: Map::new(),
                            });
                        }
                    }
                    "tool_result" => {
                        let id = block.tool_use_id.clone().unwrap_or_default();
                        let content = match &block.content {
                            Some(AnthropicContent::Text(s)) => s.clone(),
                            Some(AnthropicContent::Blocks(blocks)) => blocks
                                .iter()
                                .filter_map(|b| b.text.as_deref())
                                .collect::<Vec<_>>()
                                .join("\n"),
                            None => String::new(),
                        };
                        let mut extra = Map::new();
                        if block.is_error == Some(true) {
                            extra.insert("is_error".into(), json!(true));
                        }
                        tool_messages.push(ChatMessage {
                            role: "tool".into(),
                            content: Some(MessageContent::Text(content)),
                            name: None,
                            tool_calls: None,
                            tool_call_id: Some(id),
                            reasoning_content: None,
                            extra,
                        });
                    }
                    _ => {}
                }
            }

            // Tool results must precede the accompanying user text: OpenAI wants
            // the tool reply immediately after the assistant turn that asked.
            out.append(&mut tool_messages);

            if has_image {
                out.push(ChatMessage {
                    role: "user".into(),
                    content: Some(MessageContent::Parts(parts)),
                    name: None,
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                    extra: Map::new(),
                });
            } else if !text_parts.is_empty() {
                out.push(ChatMessage::user(text_parts.join("\n")));
            }
        }

        "assistant" => {
            let mut text = String::new();
            let mut reasoning = String::new();
            let mut tool_calls: Vec<ToolCall> = Vec::new();

            for block in msg.content.as_blocks() {
                match block.block_type.as_str() {
                    "text" => {
                        if let Some(t) = block.text {
                            text.push_str(&t);
                        }
                    }
                    "thinking" => {
                        if let Some(t) = block.thinking {
                            reasoning.push_str(&t);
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
                        extra: Map::new(),
                    }),
                    _ => {}
                }
            }

            if text.is_empty() && tool_calls.is_empty() && reasoning.is_empty() {
                return Ok(());
            }

            out.push(ChatMessage {
                role: "assistant".into(),
                content: (!text.is_empty()).then(|| MessageContent::Text(text)),
                name: None,
                tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
                tool_call_id: None,
                reasoning_content: (!reasoning.is_empty()).then_some(reasoning),
                extra: Map::new(),
            });
        }

        other => {
            return Err(CoreError::InvalidRequest(format!(
                "unsupported Anthropic role: {other}"
            )))
        }
    }
    Ok(())
}

/// Insert `"[No response received]"` tool messages for calls that were never
/// answered. Scans forward from each assistant turn over the contiguous run of
/// tool replies.
fn fill_missing_tool_responses(messages: &mut Vec<ChatMessage>) {
    let mut i = 0;
    while i < messages.len() {
        let calls: Vec<String> = if messages[i].role == "assistant" {
            messages[i]
                .tool_calls
                .as_ref()
                .map(|tcs| tcs.iter().filter_map(|tc| tc.id.clone()).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if calls.is_empty() {
            i += 1;
            continue;
        }

        let mut answered: Vec<String> = Vec::new();
        let mut j = i + 1;
        while j < messages.len() && messages[j].role == "tool" {
            if let Some(id) = &messages[j].tool_call_id {
                answered.push(id.clone());
            }
            j += 1;
        }

        let missing: Vec<String> = calls
            .into_iter()
            .filter(|id| !answered.iter().any(|a| a == id))
            .collect();
        if missing.is_empty() {
            i = j;
            continue;
        }
        let insert_at = j;
        for (offset, id) in missing.into_iter().enumerate() {
            messages.insert(
                insert_at + offset,
                ChatMessage {
                    role: "tool".into(),
                    content: Some(MessageContent::Text(MISSING_TOOL_RESPONSE.into())),
                    name: None,
                    tool_calls: None,
                    tool_call_id: Some(id),
                    reasoning_content: None,
                    extra: Map::new(),
                },
            );
        }
        i = insert_at;
    }
}

fn image_source_to_url(source: &crate::wire::anthropic::ImageSource) -> String {
    if let Some(url) = &source.url {
        return url.clone();
    }
    let mime = source.media_type.as_deref().unwrap_or("image/png");
    let data = source.data.as_deref().unwrap_or_default();
    format!("data:{mime};base64,{data}")
}

fn convert_tool_choice(choice: &AnthropicToolChoice) -> ToolChoice {
    match choice.choice_type.as_str() {
        "any" => ToolChoice::Mode("required".into()),
        "none" => ToolChoice::Mode("none".into()),
        "tool" => ToolChoice::Named(NamedToolChoice {
            choice_type: "function".into(),
            function: NamedFunction {
                name: choice.name.clone().unwrap_or_default(),
                extra: Map::new(),
            },
            extra: Map::new(),
        }),
        _ => ToolChoice::Mode("auto".into()),
    }
}

/// Drop Claude Code's billing header line, which makes some gateways answer 429.
pub fn strip_billing_header(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (idx, line) in text.lines().enumerate() {
        if idx == 0 && line.to_ascii_lowercase().starts_with("x-anthropic-billing-header:") {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
}

/// Non-streaming: OpenAI `chat.completion` → Anthropic `message`.
pub fn to_anthropic_response(
    completion: &crate::wire::openai::ChatCompletion,
    model: &str,
) -> crate::wire::anthropic::MessagesResponse {
    use crate::wire::anthropic::{openai_finish_to_claude_stop, ContentBlock, MessagesResponse};

    let mut content: Vec<ContentBlock> = Vec::new();
    if let Some(choice) = completion.choices.first() {
        if let Some(reasoning) = choice.message.reasoning_content.as_ref().filter(|r| !r.is_empty()) {
            content.push(ContentBlock::thinking(reasoning.clone(), None));
        }
        if let Some(text) = choice.message.content.as_ref().filter(|t| !t.is_empty()) {
            content.push(ContentBlock::text(text.clone()));
        }
        if let Some(calls) = &choice.message.tool_calls {
            for tc in calls {
                let input: Value = serde_json::from_str(&tc.function.arguments)
                    .unwrap_or_else(|_| json!({}));
                content.push(ContentBlock::tool_use(
                    tc.id.clone().unwrap_or_default(),
                    tc.function.name.clone(),
                    input,
                ));
            }
        }
    }

    let stop_reason = completion
        .choices
        .first()
        .and_then(|c| c.finish_reason.as_deref())
        .map(openai_finish_to_claude_stop)
        .unwrap_or_else(|| "end_turn".into());

    let usage = completion
        .usage
        .as_ref()
        .map(crate::translator::response_anthropic_to_openai::openai_usage_to_claude)
        .unwrap_or_default();

    MessagesResponse {
        id: format!("msg_{}", completion.id.trim_start_matches("chatcmpl-")),
        response_type: "message".into(),
        role: "assistant".into(),
        content,
        model: model.to_string(),
        stop_reason: Some(stop_reason),
        stop_sequence: None,
        usage,
    }
}

/// Helper for callers that only need the system text of a request.
pub fn system_text(system: &Option<SystemPrompt>) -> Option<String> {
    system
        .as_ref()
        .map(|s| strip_billing_header(&s.to_plain_text()))
        .filter(|s| !s.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::anthropic::MessagesRequest;
    use serde_json::json;

    fn req(v: Value) -> MessagesRequest {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn system_becomes_leading_message() {
        let r = req(json!({
            "model":"claude-3-5-sonnet","max_tokens":1024,
            "system":"be terse",
            "messages":[{"role":"user","content":"hi"}]
        }));
        let out = to_openai_request(&r, "gpt-4o").unwrap();
        assert_eq!(out.model, "gpt-4o");
        assert_eq!(out.messages[0].role, "system");
        assert_eq!(out.messages[0].plain_text(), "be terse");
        assert_eq!(out.messages[1].plain_text(), "hi");
    }

    #[test]
    fn billing_header_is_stripped() {
        let r = req(json!({
            "model":"m","max_tokens":10,
            "system":"x-anthropic-billing-header: abc123\nYou are helpful",
            "messages":[{"role":"user","content":"hi"}]
        }));
        let out = to_openai_request(&r, "m").unwrap();
        assert_eq!(out.messages[0].plain_text(), "You are helpful");
    }

    #[test]
    fn tool_use_and_results_map_to_openai_tool_calls() {
        let r = req(json!({
            "model":"m","max_tokens":100,
            "messages":[
                {"role":"user","content":"read it"},
                {"role":"assistant","content":[
                    {"type":"text","text":"sure"},
                    {"type":"tool_use","id":"toolu_1","name":"Read","input":{"path":"a.txt"}}
                ]},
                {"role":"user","content":[
                    {"type":"tool_result","tool_use_id":"toolu_1","content":"body"}
                ]}
            ]
        }));
        let out = to_openai_request(&r, "m").unwrap();
        assert_eq!(out.messages.len(), 3);
        let assistant = &out.messages[1];
        assert_eq!(assistant.role, "assistant");
        let tc = &assistant.tool_calls.as_ref().unwrap()[0];
        assert_eq!(tc.id.as_deref(), Some("toolu_1"));
        assert_eq!(tc.function.name, "Read");
        assert_eq!(tc.function.arguments, "{\"path\":\"a.txt\"}");
        assert_eq!(out.messages[2].role, "tool");
        assert_eq!(out.messages[2].tool_call_id.as_deref(), Some("toolu_1"));
        assert_eq!(out.messages[2].plain_text(), "body");
    }

    #[test]
    fn missing_tool_response_is_filled() {
        let r = req(json!({
            "model":"m","max_tokens":100,
            "messages":[
                {"role":"user","content":"go"},
                {"role":"assistant","content":[
                    {"type":"tool_use","id":"toolu_1","name":"Read","input":{}}
                ]},
                {"role":"user","content":"never mind"}
            ]
        }));
        let out = to_openai_request(&r, "m").unwrap();
        assert_eq!(out.messages[2].role, "tool");
        assert_eq!(out.messages[2].tool_call_id.as_deref(), Some("toolu_1"));
        assert_eq!(out.messages[2].plain_text(), MISSING_TOOL_RESPONSE);
        assert_eq!(out.messages[3].plain_text(), "never mind");
    }

    #[test]
    fn tools_and_choice_convert() {
        let r = req(json!({
            "model":"m","max_tokens":10,
            "messages":[{"role":"user","content":"x"}],
            "tools":[{"name":"Read","description":"read","input_schema":{"type":"object"}}],
            "tool_choice":{"type":"any"}
        }));
        let out = to_openai_request(&r, "m").unwrap();
        let tool = &out.tools.as_ref().unwrap()[0];
        assert_eq!(tool.function.name, "Read");
        assert_eq!(tool.function.parameters.as_ref().unwrap()["type"], "object");
        assert_eq!(out.tool_choice, Some(ToolChoice::Mode("required".into())));
    }

    #[test]
    fn named_tool_choice_maps_to_function_object() {
        let r = req(json!({
            "model":"m","max_tokens":10,
            "messages":[{"role":"user","content":"x"}],
            "tool_choice":{"type":"tool","name":"Read"}
        }));
        let out = to_openai_request(&r, "m").unwrap();
        match out.tool_choice.unwrap() {
            ToolChoice::Named(n) => assert_eq!(n.function.name, "Read"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn images_become_data_uris() {
        let r = req(json!({
            "model":"m","max_tokens":10,
            "messages":[{"role":"user","content":[
                {"type":"text","text":"look"},
                {"type":"image","source":{"type":"base64","media_type":"image/png","data":"QUJD"}}
            ]}]
        }));
        let out = to_openai_request(&r, "m").unwrap();
        match out.messages[0].content.as_ref().unwrap() {
            MessageContent::Parts(parts) => {
                assert_eq!(parts[0].text.as_deref(), Some("look"));
                assert_eq!(
                    parts[1].image_url.as_ref().unwrap().url,
                    "data:image/png;base64,QUJD"
                );
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn thinking_budget_carries_into_reasoning() {
        let r = req(json!({
            "model":"m","max_tokens":10,
            "messages":[{"role":"user","content":"x"}],
            "thinking":{"type":"enabled","budget_tokens":4000}
        }));
        let out = to_openai_request(&r, "m").unwrap();
        assert_eq!(out.extra["reasoning"]["max_tokens"], 4000);
    }

    #[test]
    fn completion_converts_back_to_message() {
        let completion: crate::wire::openai::ChatCompletion = serde_json::from_value(json!({
            "id":"chatcmpl-abc",
            "object":"chat.completion",
            "created":1,
            "model":"gpt-4o",
            "choices":[{
                "index":0,
                "message":{"role":"assistant","content":"Hello"},
                "finish_reason":"stop"
            }],
            "usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}
        }))
        .unwrap();
        let msg = to_anthropic_response(&completion, "gpt-4o");
        assert_eq!(msg.id, "msg_abc");
        assert_eq!(msg.response_type, "message");
        assert_eq!(msg.role, "assistant");
        assert_eq!(msg.content[0].text.as_deref(), Some("Hello"));
        assert_eq!(msg.stop_reason.as_deref(), Some("end_turn"));
        assert_eq!(msg.usage.input_tokens, Some(5));
        assert_eq!(msg.usage.output_tokens, Some(2));
    }
}
