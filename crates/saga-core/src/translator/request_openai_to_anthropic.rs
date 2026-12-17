//! OpenAI Chat Completions → Anthropic Messages.
//!
//! Port of `open-sse/translator/request/openai-to-claude.js`, minus the Claude
//! OAuth extras M1 does not need (the `Claude Code` system-prompt injection and
//! the empty tool-name prefix are both no-ops upstream — the prefix constant is
//! `""`). What matters for wire compatibility and is implemented here:
//!
//! 1. **System extraction** — `role:"system"` messages are lifted into the
//!    top-level `system` field; Anthropic has no system role.
//! 2. **Message merging** — consecutive same-role turns are merged into one
//!    message with a block array, because Anthropic requires strict
//!    user/assistant alternation.
//! 3. **tool_result isolation** — a `role:"tool"` message becomes a
//!    `tool_result` block that must sit alone in a user message, immediately
//!    after the assistant `tool_use` turn. Getting this wrong is the single
//!    most common cause of a 400 from Anthropic.
//! 4. **max_tokens** — `adjustMaxTokens` parity: default 64000, raised to
//!    32000 when tools are present, always > `thinking.budget_tokens`, never
//!    above the model ceiling.
//! 5. **Tools** — `{type:"function",function:{…}}` → `{name,description,input_schema}`;
//!    native (non-function) tools pass through untouched.

use serde_json::{json, Map, Value};

use crate::error::CoreError;
use crate::wire::anthropic::{
    AnthropicContent, AnthropicMessage, AnthropicTool, AnthropicToolChoice, CacheControl,
    ContentBlock, ImageSource, MessagesRequest, SystemBlock, SystemPrompt, ThinkingConfig,
};
use crate::wire::openai::{
    ChatCompletionRequest, ChatMessage, MessageContent, NamedToolChoice, StopSequence, ToolChoice,
};

/// Upstream `DEFAULT_MAX_TOKENS` (`open-sse/config/runtimeConfig.js:70`).
pub const DEFAULT_MAX_TOKENS: u32 = 64_000;
/// Upstream `DEFAULT_MIN_TOKENS` — floor applied when tools are present.
pub const DEFAULT_MIN_TOKENS: u32 = 32_000;

/// Anthropic requires `max_tokens` and rejects a value above the model's
/// output ceiling. Upstream resolves the ceiling from the capabilities
/// registry; M1 has no capabilities table in Rust yet, so it passes the
/// caller-supplied ceiling (from `catalog/models.json` `maxOutput`) or `None`.
pub fn adjust_max_tokens(req: &ChatCompletionRequest, ceiling: Option<u32>) -> u32 {
    let mut max_tokens = req.requested_max_tokens().unwrap_or(DEFAULT_MAX_TOKENS);

    let has_tools = req.tools.as_ref().is_some_and(|t| !t.is_empty());
    if has_tools && max_tokens < DEFAULT_MIN_TOKENS {
        max_tokens = DEFAULT_MIN_TOKENS;
    }

    // `thinking` is not a typed OpenAI field; read it from the pass-through map
    // so an OpenAI-shaped request that carries Anthropic thinking still works.
    if let Some(budget) = req
        .extra
        .get("thinking")
        .and_then(|t| t.get("budget_tokens"))
        .and_then(Value::as_u64)
    {
        let budget = budget.min(u32::MAX as u64) as u32;
        if max_tokens <= budget {
            max_tokens = budget.saturating_add(1024);
        }
    }

    if let Some(ceiling) = ceiling.filter(|c| *c > 0) {
        if max_tokens > ceiling {
            max_tokens = ceiling;
        }
    }
    max_tokens
}

/// Translate a request. `model` is the upstream model id (post-resolution).
pub fn to_anthropic_request(
    req: &ChatCompletionRequest,
    model: &str,
    max_output_ceiling: Option<u32>,
) -> Result<MessagesRequest, CoreError> {
    if req.messages.is_empty() {
        return Err(CoreError::InvalidRequest("messages must not be empty".into()));
    }

    let mut system_parts: Vec<String> = Vec::new();
    let mut messages: Vec<AnthropicMessage> = Vec::new();

    // ── 1. system extraction ────────────────────────────────────────────────
    let non_system: Vec<&ChatMessage> = req
        .messages
        .iter()
        .filter(|m| {
            if m.role == "system" || m.role == "developer" {
                system_parts.push(m.plain_text());
                false
            } else {
                true
            }
        })
        .collect();

    // ── 2/3. merge + isolate tool_result ────────────────────────────────────
    let mut current_role: Option<&'static str> = None;
    let mut current_blocks: Vec<ContentBlock> = Vec::new();

    for msg in non_system {
        let new_role = if msg.role == "user" || msg.role == "tool" {
            "user"
        } else {
            "assistant"
        };
        let blocks = content_blocks(msg)?;
        let has_tool_result = blocks.iter().any(|b| b.block_type == "tool_result");
        let has_tool_use = blocks.iter().any(|b| b.block_type == "tool_use");

        if has_tool_result {
            // A tool_result turn must stand alone and follow the tool_use turn.
            flush(&mut messages, &mut current_role, &mut current_blocks);
            let (results, others): (Vec<_>, Vec<_>) = blocks
                .into_iter()
                .partition(|b| b.block_type == "tool_result");
            messages.push(AnthropicMessage::blocks("user", results));
            if !others.is_empty() {
                current_role = Some(new_role);
                current_blocks = others;
            }
            continue;
        }

        if current_role != Some(new_role) {
            flush(&mut messages, &mut current_role, &mut current_blocks);
            current_role = Some(new_role);
        }
        current_blocks.extend(blocks);

        // Close the assistant turn right after tool_use so the following
        // tool_result lands in its own user message.
        if has_tool_use {
            flush(&mut messages, &mut current_role, &mut current_blocks);
        }
    }
    flush(&mut messages, &mut current_role, &mut current_blocks);

    if messages.is_empty() {
        return Err(CoreError::InvalidRequest(
            "no user/assistant messages after system extraction".into(),
        ));
    }

    // Prompt caching: mark the last cacheable block of the last assistant turn
    // (upstream does the same so multi-turn Claude Code sessions hit the cache).
    if let Some(last_assistant) = messages.iter_mut().rev().find(|m| m.role == "assistant") {
        if let AnthropicContent::Blocks(blocks) = &mut last_assistant.content {
            if let Some(block) = blocks.iter_mut().rev().find(|b| {
                matches!(
                    b.block_type.as_str(),
                    "text" | "tool_use" | "tool_result" | "image"
                )
            }) {
                block.cache_control = Some(CacheControl {
                    cache_type: "ephemeral".into(),
                    ttl: None,
                });
            }
        }
    }

    // ── response_format → system instruction ────────────────────────────────
    if let Some(rf) = &req.response_format {
        match rf.get("type").and_then(Value::as_str) {
            Some("json_schema") => {
                if let Some(schema) = rf
                    .get("json_schema")
                    .and_then(|j| j.get("schema"))
                    .filter(|s| !s.is_null())
                {
                    let pretty = serde_json::to_string_pretty(schema)
                        .unwrap_or_else(|_| schema.to_string());
                    system_parts.push(format!(
                        "You must respond with valid JSON that strictly follows this JSON schema:\n```json\n{pretty}\n```\nRespond ONLY with the JSON object, no other text."
                    ));
                }
            }
            Some("json_object") => system_parts.push(
                "You must respond with valid JSON. Respond ONLY with a JSON object, no other text."
                    .into(),
            ),
            _ => {}
        }
    }

    let system = if system_parts.is_empty() {
        None
    } else {
        Some(SystemPrompt::Blocks(vec![SystemBlock {
            block_type: "text".into(),
            text: system_parts.join("\n"),
            cache_control: Some(CacheControl {
                cache_type: "ephemeral".into(),
                ttl: Some("1h".into()),
            }),
            extra: Map::new(),
        }]))
    };

    // ── tools ───────────────────────────────────────────────────────────────
    let tools = req.tools.as_ref().filter(|t| !t.is_empty()).map(|tools| {
        let mut out: Vec<AnthropicTool> = tools
            .iter()
            .map(|tool| {
                // Native tools (e.g. `web_search_20250305`) have no `function`
                // wrapper; keep their own schema untouched.
                if tool.tool_type != "function" {
                    let mut extra = Map::new();
                    extra.insert("type".into(), json!(tool.tool_type));
                    if let Some(obj) = tool.extra.get("input_schema") {
                        return AnthropicTool {
                            name: tool.function.name.clone(),
                            description: None,
                            input_schema: Some(obj.clone()),
                            cache_control: None,
                            extra,
                        };
                    }
                }
                AnthropicTool {
                    name: tool.function.name.clone(),
                    description: tool.function.description.clone().or_else(|| Some(String::new())),
                    input_schema: Some(
                        tool.function
                            .parameters
                            .clone()
                            .unwrap_or_else(|| json!({"type": "object", "properties": {}, "required": []})),
                    ),
                    cache_control: None,
                    extra: Map::new(),
                }
            })
            .collect();
        if let Some(last) = out.last_mut() {
            last.cache_control = Some(CacheControl {
                cache_type: "ephemeral".into(),
                ttl: Some("1h".into()),
            });
        }
        out
    });

    let tool_choice = req.tool_choice.as_ref().map(convert_tool_choice);

    let thinking = req
        .extra
        .get("thinking")
        .and_then(|t| serde_json::from_value::<ThinkingConfig>(t.clone()).ok());

    Ok(MessagesRequest {
        model: model.to_string(),
        max_tokens: adjust_max_tokens(req, max_output_ceiling),
        messages,
        system,
        temperature: req.temperature,
        top_p: req.top_p,
        top_k: None,
        stop_sequences: req.stop.clone().map(StopSequence::into_vec),
        stream: Some(req.wants_stream()),
        tools,
        tool_choice,
        thinking,
        metadata: None,
        extra: Map::new(),
    })
}

fn flush(
    messages: &mut Vec<AnthropicMessage>,
    role: &mut Option<&'static str>,
    blocks: &mut Vec<ContentBlock>,
) {
    if let Some(role) = role.take() {
        if !blocks.is_empty() {
            messages.push(AnthropicMessage::blocks(role, std::mem::take(blocks)));
        }
    }
}

/// Convert one OpenAI message into Anthropic content blocks.
fn content_blocks(msg: &ChatMessage) -> Result<Vec<ContentBlock>, CoreError> {
    let mut blocks: Vec<ContentBlock> = Vec::new();

    match msg.role.as_str() {
        "tool" => {
            let id = msg.tool_call_id.clone().unwrap_or_default();
            if id.is_empty() {
                return Err(CoreError::InvalidRequest(
                    "tool message is missing tool_call_id".into(),
                ));
            }
            blocks.push(ContentBlock::tool_result(
                id,
                convert_tool_result_content(msg.content.as_ref()),
                None,
            ));
        }
        "user" => match msg.content.as_ref() {
            Some(MessageContent::Text(text)) => {
                if !text.is_empty() {
                    blocks.push(ContentBlock::text(text.clone()));
                }
            }
            Some(MessageContent::Parts(parts)) => {
                for part in parts {
                    match part.part_type.as_str() {
                        "text" => {
                            if let Some(text) = part.text.as_ref().filter(|t| !t.is_empty()) {
                                blocks.push(ContentBlock::text(text.clone()));
                            }
                        }
                        "image_url" => {
                            if let Some(img) = &part.image_url {
                                if let Some(block) = image_block(&img.url) {
                                    blocks.push(block);
                                }
                            }
                        }
                        "image" => {
                            // Already Anthropic-shaped (a proxy client sent it).
                            if let Some(source) = part.extra.get("source") {
                                if let Ok(source) =
                                    serde_json::from_value::<ImageSource>(source.clone())
                                {
                                    let mut block = ContentBlock::text("");
                                    block.block_type = "image".into();
                                    block.text = None;
                                    block.source = Some(source);
                                    blocks.push(block);
                                }
                            }
                        }
                        "file" => {
                            if let Some(block) = file_block(part) {
                                blocks.push(block);
                            }
                        }
                        _ => {}
                    }
                }
            }
            None => {}
        },
        "assistant" => {
            match msg.content.as_ref() {
                Some(MessageContent::Text(text)) => {
                    if !text.is_empty() {
                        blocks.push(ContentBlock::text(text.clone()));
                    }
                }
                Some(MessageContent::Parts(parts)) => {
                    for part in parts {
                        match part.part_type.as_str() {
                            "text" => {
                                if let Some(text) = part.text.as_ref().filter(|t| !t.is_empty()) {
                                    blocks.push(ContentBlock::text(text.clone()));
                                }
                            }
                            "tool_use" => {
                                blocks.push(ContentBlock::tool_use(
                                    part.extra
                                        .get("id")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string(),
                                    part.extra
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string(),
                                    part.extra.get("input").cloned().unwrap_or_else(|| json!({})),
                                ));
                            }
                            "thinking" => {
                                let text = part
                                    .extra
                                    .get("thinking")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string();
                                let signature = part
                                    .extra
                                    .get("signature")
                                    .and_then(Value::as_str)
                                    .map(str::to_string);
                                blocks.push(ContentBlock::thinking(text, signature));
                            }
                            _ => {}
                        }
                    }
                }
                None => {}
            }

            // Assistant tool calls (the normal OpenAI shape).
            if let Some(tool_calls) = &msg.tool_calls {
                for tc in tool_calls {
                    let input = serde_json::from_str::<Value>(&tc.function.arguments)
                        .unwrap_or_else(|_| json!(tc.function.arguments));
                    blocks.push(ContentBlock::tool_use(
                        tc.id.clone().unwrap_or_default(),
                        tc.function.name.clone(),
                        input,
                    ));
                }
            }
        }
        other => {
            return Err(CoreError::InvalidRequest(format!(
                "unsupported message role: {other}"
            )))
        }
    }

    Ok(blocks)
}

/// A tool message may carry an OpenAI content array (text + image parts).
/// Anthropic `tool_result.content` accepts text/image blocks, so map what we
/// can and fall back to the original payload when nothing converts.
fn convert_tool_result_content(content: Option<&MessageContent>) -> AnthropicContent {
    match content {
        None => AnthropicContent::Text(String::new()),
        Some(MessageContent::Text(s)) => AnthropicContent::Text(s.clone()),
        Some(MessageContent::Parts(parts)) => {
            let mut blocks = Vec::new();
            for part in parts {
                match part.part_type.as_str() {
                    "text" => {
                        if let Some(text) = part.text.as_ref().filter(|t| !t.is_empty()) {
                            blocks.push(ContentBlock::text(text.clone()));
                        }
                    }
                    "image_url" => {
                        if let Some(img) = &part.image_url {
                            if let Some(block) = image_block(&img.url) {
                                blocks.push(block);
                            }
                        }
                    }
                    "image" => {
                        if let Some(source) = part.extra.get("source") {
                            if let Ok(source) = serde_json::from_value::<ImageSource>(source.clone())
                            {
                                let mut block = ContentBlock::text("");
                                block.block_type = "image".into();
                                block.text = None;
                                block.source = Some(source);
                                blocks.push(block);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if blocks.is_empty() {
                AnthropicContent::Blocks(Vec::new())
            } else {
                AnthropicContent::Blocks(blocks)
            }
        }
    }
}

fn image_block(url: &str) -> Option<ContentBlock> {
    let mut block = ContentBlock::text("");
    block.block_type = "image".into();
    block.text = None;
    block.source = Some(if let Some((mime, data)) = parse_data_uri(url) {
        ImageSource::base64(mime, data)
    } else if url.starts_with("http://") || url.starts_with("https://") {
        ImageSource::url(url)
    } else {
        return None;
    });
    Some(block)
}

fn file_block(part: &crate::wire::openai::ContentPart) -> Option<ContentBlock> {
    let file_data = part
        .file
        .as_ref()
        .and_then(|f| f.get("file_data"))
        .and_then(Value::as_str)?;
    let (mime, data) = parse_data_uri(file_data)?;
    // Claude rejects non-PDF documents; silently drop other mimes (upstream
    // does the same in `modality.js`).
    if mime != "application/pdf" {
        return None;
    }
    let mut block = ContentBlock::text("");
    block.block_type = "document".into();
    block.text = None;
    block.source = Some(ImageSource::base64(mime, data));
    Some(block)
}

/// `data:image/png;base64,AAAA` → `("image/png", "AAAA")`.
pub fn parse_data_uri(uri: &str) -> Option<(String, String)> {
    let rest = uri.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let mime = meta.split(';').next()?.trim();
    if mime.is_empty() || !meta.contains("base64") {
        return None;
    }
    Some((mime.to_string(), data.to_string()))
}

/// OpenAI `tool_choice` → Anthropic. Anthropic accepts only
/// `auto | any | tool | none`; anything else is coerced to `auto` so a stray
/// OpenAI `"function"` can never reach the upstream as a 400.
fn convert_tool_choice(choice: &ToolChoice) -> AnthropicToolChoice {
    match choice {
        ToolChoice::Mode(mode) => {
            let choice_type = match mode.as_str() {
                "required" => "any",
                "none" => "none",
                "auto" => "auto",
                _ => "auto",
            };
            AnthropicToolChoice {
                choice_type: choice_type.into(),
                name: None,
                disable_parallel_tool_use: None,
                extra: Map::new(),
            }
        }
        ToolChoice::Named(NamedToolChoice { function, .. }) => AnthropicToolChoice {
            choice_type: "tool".into(),
            name: Some(function.name.clone()),
            disable_parallel_tool_use: None,
            extra: Map::new(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::openai::ChatCompletionRequest;
    use serde_json::json;

    fn req(v: Value) -> ChatCompletionRequest {
        serde_json::from_value(v).unwrap()
    }

    fn blocks_of(msg: &AnthropicMessage) -> Vec<&ContentBlock> {
        match &msg.content {
            AnthropicContent::Blocks(b) => b.iter().collect(),
            AnthropicContent::Text(_) => Vec::new(),
        }
    }

    #[test]
    fn system_messages_are_lifted_out() {
        let r = req(json!({
            "model": "claude-3-5-sonnet",
            "messages": [
                {"role": "system", "content": "be terse"},
                {"role": "user", "content": "hi"}
            ]
        }));
        let out = to_anthropic_request(&r, "claude-3-5-sonnet", None).unwrap();
        assert_eq!(out.system.as_ref().unwrap().to_plain_text(), "be terse");
        assert_eq!(out.messages.len(), 1);
        assert_eq!(out.messages[0].role, "user");
    }

    #[test]
    fn consecutive_user_turns_are_merged() {
        let r = req(json!({
            "model": "m",
            "messages": [
                {"role": "user", "content": "a"},
                {"role": "user", "content": "b"}
            ]
        }));
        let out = to_anthropic_request(&r, "m", None).unwrap();
        assert_eq!(out.messages.len(), 1);
        let texts: Vec<_> = blocks_of(&out.messages[0])
            .iter()
            .filter_map(|b| b.text.clone())
            .collect();
        assert_eq!(texts, vec!["a", "b"]);
    }

    #[test]
    fn tool_result_lands_alone_after_tool_use() {
        let r = req(json!({
            "model": "m",
            "messages": [
                {"role": "user", "content": "read the file"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "call_1", "type": "function",
                     "function": {"name": "Read", "arguments": "{\"path\":\"a.txt\"}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "file body"},
                {"role": "assistant", "content": "done"}
            ]
        }));
        let out = to_anthropic_request(&r, "m", None).unwrap();
        assert_eq!(out.messages.len(), 4);
        assert_eq!(out.messages[0].role, "user");
        assert_eq!(out.messages[1].role, "assistant");
        assert_eq!(out.messages[1].content.as_blocks()[0].block_type, "tool_use");
        assert_eq!(out.messages[2].role, "user");
        let result = &out.messages[2].content.as_blocks()[0];
        assert_eq!(result.block_type, "tool_result");
        assert_eq!(result.tool_use_id.as_deref(), Some("call_1"));
        assert_eq!(out.messages[3].role, "assistant");
    }

    #[test]
    fn max_tokens_defaults_and_floors_with_tools() {
        let plain = req(json!({"model": "m", "messages": [{"role":"user","content":"x"}]}));
        assert_eq!(adjust_max_tokens(&plain, None), DEFAULT_MAX_TOKENS);

        let tiny = req(json!({
            "model": "m", "max_tokens": 100,
            "messages": [{"role":"user","content":"x"}],
            "tools": [{"type":"function","function":{"name":"f","parameters":{}}}]
        }));
        assert_eq!(adjust_max_tokens(&tiny, None), DEFAULT_MIN_TOKENS);

        // Ceiling wins over the default.
        assert_eq!(adjust_max_tokens(&plain, Some(8192)), 8192);
    }

    #[test]
    fn thinking_budget_forces_larger_max_tokens() {
        let r = req(json!({
            "model": "m", "max_tokens": 2000,
            "messages": [{"role":"user","content":"x"}],
            "thinking": {"type": "enabled", "budget_tokens": 5000}
        }));
        assert_eq!(adjust_max_tokens(&r, None), 6024);
    }

    #[test]
    fn tools_convert_with_schema_and_cache_control() {
        let r = req(json!({
            "model": "m",
            "messages": [{"role":"user","content":"x"}],
            "tools": [{"type":"function","function":{
                "name":"Read","description":"read a file",
                "parameters":{"type":"object","properties":{"path":{"type":"string"}}}
            }}]
        }));
        let out = to_anthropic_request(&r, "m", None).unwrap();
        let tools = out.tools.unwrap();
        assert_eq!(tools[0].name, "Read");
        assert_eq!(tools[0].description.as_deref(), Some("read a file"));
        assert_eq!(tools[0].input_schema.as_ref().unwrap()["type"], "object");
        assert!(tools[0].cache_control.is_some());
    }

    #[test]
    fn tool_choice_maps_only_to_accepted_types() {
        let named = convert_tool_choice(&ToolChoice::Named(NamedToolChoice {
            choice_type: "function".into(),
            function: crate::wire::openai::NamedFunction {
                name: "Read".into(),
                extra: Map::new(),
            },
            extra: Map::new(),
        }));
        assert_eq!(named.choice_type, "tool");
        assert_eq!(named.name.as_deref(), Some("Read"));

        let required = convert_tool_choice(&ToolChoice::Mode("required".into()));
        assert_eq!(required.choice_type, "any");
        let auto = convert_tool_choice(&ToolChoice::Mode("function".into()));
        assert_eq!(auto.choice_type, "auto");
    }

    #[test]
    fn json_schema_response_format_becomes_system_instruction() {
        let r = req(json!({
            "model": "m",
            "messages": [{"role":"user","content":"x"}],
            "response_format": {"type":"json_schema","json_schema":{"schema":{"type":"object"}}}
        }));
        let out = to_anthropic_request(&r, "m", None).unwrap();
        let text = out.system.unwrap().to_plain_text();
        assert!(text.contains("strictly follows this JSON schema"));
        assert!(text.contains("\"type\": \"object\""));
    }

    #[test]
    fn image_data_uri_becomes_base64_source() {
        let r = req(json!({
            "model": "m",
            "messages": [{"role":"user","content":[
                {"type":"text","text":"what is this"},
                {"type":"image_url","image_url":{"url":"data:image/png;base64,QUJD"}}
            ]}]
        }));
        let out = to_anthropic_request(&r, "m", None).unwrap();
        let blocks = blocks_of(&out.messages[0]);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1].block_type, "image");
        let src = blocks[1].source.as_ref().unwrap();
        assert_eq!(src.source_type, "base64");
        assert_eq!(src.media_type.as_deref(), Some("image/png"));
        assert_eq!(src.data.as_deref(), Some("QUJD"));
    }

    #[test]
    fn empty_messages_is_rejected() {
        let r = req(json!({"model": "m", "messages": []}));
        assert!(to_anthropic_request(&r, "m", None).is_err());
    }

    #[test]
    fn data_uri_parser() {
        assert_eq!(
            parse_data_uri("data:image/png;base64,AAA"),
            Some(("image/png".into(), "AAA".into()))
        );
        assert_eq!(parse_data_uri("https://x/y.png"), None);
        assert_eq!(parse_data_uri("data:image/png,AAA"), None);
    }
}
