//! Request pipeline: resolve → translate → execute (docs/01 §3, §6, §10).
//!
//! This is the part the server calls. It owns the decisions that depend on
//! both formats at once — which translator pair applies, whether the upstream
//! must stream regardless of what the client asked, and what the client-visible
//! model string should be — and nothing else. HTTP framing stays in
//! `saga-server`, DB access stays in `saga-db`, so this module is testable with a
//! [`StaticExecutor`] and no I/O.
//!
//! Streaming rule (docs/07 §3 rule 2): a streaming request returns the
//! translated stream immediately. There is no path here that reads an upstream
//! SSE body to completion.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use crate::catalog::ProviderFormat;
use crate::error::CoreError;
use crate::executor::{Executor, RequestSpec, UpstreamResponse};
use crate::resolver::{ModelResolver, ResolvedModel};
use crate::stream::{translate_stream, StreamMeter, StreamTranslator};
use crate::translator::{
    openai_passthrough, request_anthropic_to_openai, request_openai_to_anthropic,
    response_anthropic_to_openai, response_openai_to_anthropic, TranslationPath,
};
use crate::wire::anthropic::MessagesRequest;
use crate::wire::openai::ChatCompletionRequest;
use crate::wire::Format;

/// Client dialect of the inbound request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientDialect {
    /// `POST /v1/chat/completions`
    OpenAiChat,
    /// `POST /v1/messages`
    AnthropicMessages,
}

impl ClientDialect {
    pub fn format(self) -> Format {
        match self {
            ClientDialect::OpenAiChat => Format::OpenAi,
            ClientDialect::AnthropicMessages => Format::Claude,
        }
    }
}

/// Per-request inputs that are not part of the body.
#[derive(Debug, Clone)]
pub struct ProxyContext {
    /// API key for the upstream provider (from the connection row).
    pub api_key: Option<String>,
    /// Per-connection base URL override (`providerSpecificData.baseUrl`).
    pub base_url_override: Option<String>,
    /// Static headers from the provider registry.
    pub extra_headers: Vec<(String, String)>,
    /// Client asked for a stream.
    pub client_stream: bool,
    /// Seconds since epoch, injected so translations stay deterministic.
    pub now_unix: u64,
}

impl Default for ProxyContext {
    fn default() -> Self {
        ProxyContext {
            api_key: None,
            base_url_override: None,
            extra_headers: Vec::new(),
            client_stream: false,
            now_unix: now_unix(),
        }
    }
}

impl ProxyContext {
    pub fn new(api_key: Option<String>) -> Self {
        ProxyContext {
            api_key,
            ..Default::default()
        }
    }

    pub fn with_base_url(mut self, base: impl Into<String>) -> Self {
        self.base_url_override = Some(base.into());
        self
    }

    pub fn with_stream(mut self, stream: bool) -> Self {
        self.client_stream = stream;
        self
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_headers.push((name.into(), value.into()));
        self
    }

}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// What the upstream must be sent, plus how to interpret its reply.
#[derive(Debug)]
pub struct PreparedRequest {
    pub path: TranslationPath,
    pub spec: RequestSpec,
    /// Body to POST, already in the upstream dialect.
    pub body: Value,
    /// Model string the client used (echoed back in responses).
    pub client_model: String,
    /// Resolved provider + upstream model id.
    pub resolved: ResolvedModel,
    /// Upstream will stream even if the client asked for JSON.
    pub upstream_stream: bool,
    /// Provider dialect.
    pub upstream_format: ProviderFormat,
}

/// Result of a completed non-streaming request.
#[derive(Debug)]
pub struct CompletedResponse {
    /// Client-dialect response body.
    pub body: Value,
    /// Upstream HTTP status (2xx on success).
    pub upstream_status: u16,
    pub resolved: ResolvedModel,
    pub client_model: String,
}

/// Successful streaming result: a client-dialect SSE frame stream.
pub struct StreamingResponse {
    pub stream: std::pin::Pin<
        Box<dyn futures::Stream<Item = Result<bytes::Bytes, CoreError>> + Send>,
    >,
    pub meter: StreamMeter,
    pub resolved: ResolvedModel,
    pub client_model: String,
    /// Content-Type to answer with.
    pub content_type: &'static str,
}

impl std::fmt::Debug for StreamingResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamingResponse")
            .field("resolved", &self.resolved)
            .field("client_model", &self.client_model)
            .finish()
    }
}

/// Build the upstream request for an OpenAI-format client body.
pub fn prepare_openai(
    resolver: &ModelResolver,
    body: &ChatCompletionRequest,
    ctx: &ProxyContext,
) -> Result<PreparedRequest, CoreError> {
    let resolved = resolver.resolve(&body.model)?;
    let provider = resolved.provider.clone();
    prepare(
        resolver,
        resolved,
        ctx,
        Format::OpenAi,
        |upstream_model| {
            // Provider output ceiling, when the catalog knows it.
            let ceiling = max_output_for(&provider, upstream_model);
            Ok(Bodies {
                claude: serde_json::to_value(
                    request_openai_to_anthropic::to_anthropic_request(body, upstream_model, ceiling)?,
                )
                .unwrap_or(Value::Null),
                openai: openai_passthrough::normalize_openai_request(body, upstream_model)?,
            })
        },
    )
}

/// Build the upstream request for an Anthropic-format client body.
pub fn prepare_anthropic(
    resolver: &ModelResolver,
    body: &MessagesRequest,
    ctx: &ProxyContext,
) -> Result<PreparedRequest, CoreError> {
    let resolved = resolver.resolve(&body.model)?;
    prepare(
        resolver,
        resolved,
        ctx,
        Format::Claude,
        |upstream_model| {
            Ok(Bodies {
                claude: serde_json::to_value(body).unwrap_or(Value::Null),
                openai: serde_json::to_value(
                    request_anthropic_to_openai::to_openai_request(body, upstream_model)?,
                )
                .unwrap_or(Value::Null),
            })
        },
    )
}

/// The request body in both dialects; [`prepare`] picks by upstream format.
///
/// Building both is not wasteful — each translation is a pure in-memory map
/// over a body we already parsed, and it keeps `prepare` free of the
/// client-dialect special cases that would otherwise duplicate the URL,
/// header and force-stream logic.
struct Bodies {
    claude: Value,
    openai: Value,
}

/// Shared preparation: pick the pair, build the URL/headers, choose the body.
fn prepare<F>(
    resolver: &ModelResolver,
    resolved: ResolvedModel,
    ctx: &ProxyContext,
    client_format: Format,
    build_bodies: F,
) -> Result<PreparedRequest, CoreError>
where
    F: FnOnce(&str) -> Result<Bodies, CoreError>,
{
    let spec = resolver.provider_spec(&resolved.provider)?;
    let Some(upstream_format) = spec.format.client_format() else {
        return Err(CoreError::InvalidRequest(format!(
            "provider `{}` speaks the `{}` dialect, which this build cannot execute",
            spec.id,
            spec.format.as_str()
        )));
    };
    let path = TranslationPath::between(client_format, upstream_format);

    let url = spec
        .request_url(ctx.base_url_override.as_deref())
        .ok_or_else(|| {
            CoreError::InvalidRequest(format!(
                "provider `{}` has no endpoint URL configured",
                spec.id
            ))
        })?;

    let Bodies { claude, openai } = build_bodies(&resolved.model)?;
    let mut body = match upstream_format {
        Format::Claude => claude,
        Format::OpenAi => openai,
    };

    // A provider with `forceStream` (OpenAI) rejects `stream:false` for some
    // models; M1 follows upstream and forces streaming, then folds it back into
    // a single JSON body for non-streaming clients.
    let upstream_stream = ctx.client_stream || spec.force_stream;
    // The body must agree with the transport: an upstream told to stream has to
    // be asked for a stream, and vice versa. Translators emit `stream` from the
    // client's request, which is wrong for force-stream providers.
    if let Some(obj) = body.as_object_mut() {
        obj.insert("stream".into(), Value::Bool(upstream_stream));
    }
    let codebuddy = crate::quirks::codebuddy::variant(&spec.id);
    if let Some(v) = codebuddy {
        crate::quirks::codebuddy::shape_body(v, &mut body);
    }


    let provider_format = spec.format.clone();
    let mut spec = RequestSpec::new(url, provider_format.clone())
        .with_api_key(ctx.api_key.clone())
        .with_stream(upstream_stream);
    if let Some(v) = codebuddy {
        for (name, value) in crate::quirks::codebuddy::static_headers(v) {
            spec = spec.with_header(name, value);
        }
        for (name, value) in crate::quirks::codebuddy::request_id_headers() {
            spec = spec.with_header(name, value);
        }
    }
    for (name, value) in &ctx.extra_headers {
        spec = spec.with_header(name.clone(), value.clone());
    }

    Ok(PreparedRequest {
        path,
        spec,
        body,
        client_model: ctx_client_model(ctx, &resolved),
        resolved,
        upstream_stream,
        upstream_format: provider_format,
    })
}

fn ctx_client_model(_ctx: &ProxyContext, resolved: &ResolvedModel) -> String {
    resolved.requested()
}

impl ResolvedModel {
    /// Model string the client used, reconstructed for response echoes.
    pub fn requested(&self) -> String {
        match &self.requested_prefix {
            Some(prefix) => format!("{prefix}/{}", self.model),
            None => self.model.clone(),
        }
    }
}

/// Output ceiling from the embedded model catalog, when present.
fn max_output_for(provider: &str, model: &str) -> Option<u32> {
    crate::catalog::model_max_output(provider, model)
}

/// Execute a prepared non-streaming request and translate the reply.
pub async fn execute_non_streaming(
    executor: &dyn Executor,
    prepared: PreparedRequest,
    client: ClientDialect,
) -> Result<CompletedResponse, CoreError> {
    let mut response = executor.execute(&prepared.spec, prepared.body.clone()).await?;

    // Provider demanded a stream but the client wants JSON: fold it.
    if !response.is_success() {
        return Err(response.into_error());
    }
    if let Some(stream) = response.body.take() {
        let folded = fold_stream_to_json(
            stream,
            upstream_format(&prepared.path),
            &prepared.resolved.model,
        )
        .await?;
        return Ok(CompletedResponse {
            body: translate_completion(folded, prepared.path, client, &prepared.client_model)?,
            upstream_status: response.status,
            resolved: prepared.resolved,
            client_model: prepared.client_model,
        });
    }

    let upstream_json = response
        .json
        .clone()
        .ok_or_else(|| CoreError::Protocol("upstream returned no JSON body".into()))?;

    Ok(CompletedResponse {
        body: translate_completion(upstream_json, prepared.path, client, &prepared.client_model)?,
        upstream_status: response.status,
        resolved: prepared.resolved,
        client_model: prepared.client_model,
    })
}

/// Upstream dialect implied by a translation path.
fn upstream_format(path: &TranslationPath) -> Format {
    match path {
        TranslationPath::OpenAiToClaude | TranslationPath::ClaudePassthrough => Format::Claude,
        TranslationPath::OpenAiPassthrough | TranslationPath::ClaudeToOpenAi => Format::OpenAi,
    }
}

/// Translate a non-streaming upstream body into the client dialect.
fn translate_completion(
    upstream: Value,
    path: TranslationPath,
    client: ClientDialect,
    client_model: &str,
) -> Result<Value, CoreError> {
    match (client, path) {
        // OpenAI client, OpenAI upstream: echo the client's model string.
        (ClientDialect::OpenAiChat, TranslationPath::OpenAiPassthrough) => {
            Ok(openai_passthrough::normalize_openai_response(upstream, client_model))
        }
        // OpenAI client, Anthropic upstream.
        (ClientDialect::OpenAiChat, TranslationPath::OpenAiToClaude) => {
            let msg: crate::wire::anthropic::MessagesResponse = serde_json::from_value(upstream)
                .map_err(|e| {
                    CoreError::Protocol(format!("upstream message is not Anthropic-shaped: {e}"))
                })?;
            let completion = response_anthropic_to_openai::to_openai_completion(
                &msg,
                now_unix(),
                client_model,
            );
            serde_json::to_value(completion)
                .map_err(|e| CoreError::Protocol(format!("response serialize failed: {e}")))
        }
        // Anthropic client, OpenAI upstream.
        (ClientDialect::AnthropicMessages, TranslationPath::ClaudeToOpenAi) => {
            response_openai_to_anthropic::completion_to_message(&upstream, client_model).ok_or_else(
                || CoreError::Protocol("upstream completion is not OpenAI-shaped".into()),
            )
        }
        // Anthropic client, Anthropic upstream: normalize the model echo.
        (ClientDialect::AnthropicMessages, TranslationPath::ClaudePassthrough) => {
            let mut body = upstream;
            if let Some(obj) = body.as_object_mut() {
                obj.insert("model".into(), Value::String(client_model.to_string()));
            }
            Ok(body)
        }
        // Paths are derived from the client dialect, so every arm below is
        // unreachable; they exist to keep the match total without a panic.
        (
            ClientDialect::OpenAiChat,
            TranslationPath::ClaudePassthrough | TranslationPath::ClaudeToOpenAi,
        )
        | (
            ClientDialect::AnthropicMessages,
            TranslationPath::OpenAiPassthrough | TranslationPath::OpenAiToClaude,
        ) => Err(CoreError::Protocol(
            "translator path does not match client dialect".into(),
        )),
    }
}

/// Fold an upstream SSE body into one **upstream-native** response object.
///
/// Used only when a provider forces streaming but the client asked for JSON.
/// Producing the upstream-native object (not the client-dialect one) means the
/// existing [`translate_completion`] handles the client side exactly as it does
/// for a non-streaming upstream reply — one translation path, not two.
///
/// The fold is incremental: chunks are consumed one at a time. The resulting
/// text is necessarily materialized (that is what a non-streaming response is);
/// it is bounded by `max_tokens`, not by connection count.
pub(crate) async fn fold_stream_to_json(
    stream: crate::executor::ByteStream,
    upstream_format: Format,
    upstream_model: &str,
) -> Result<Value, CoreError> {
    use eventsource_stream::Eventsource;
    use futures::StreamExt;

    let mut events = Box::pin(stream.eventsource());

    match upstream_format {
        // OpenAI upstream stream → one `chat.completion` object.
        Format::OpenAi => {
            let mut text = String::new();
            let mut reasoning = String::new();
            let mut tool_calls: Vec<Value> = Vec::new();
            let mut finish_reason: Option<String> = None;
            let mut usage: Option<Value> = None;
            let mut id = "chatcmpl-folded".to_string();
            let mut model = upstream_model.to_string();

            while let Some(event) = events.next().await {
                let event = event.map_err(|e| CoreError::Transport(e.to_string()))?;
                let data = event.data.trim();
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                let Ok(chunk) = serde_json::from_str::<Value>(data) else {
                    continue;
                };
                if let Some(v) = chunk.get("id").and_then(Value::as_str) {
                    id = v.to_string();
                }
                if let Some(v) = chunk.get("model").and_then(Value::as_str) {
                    model = v.to_string();
                }
                if let Some(u) = chunk.get("usage").filter(|u| !u.is_null()) {
                    usage = Some(u.clone());
                }
                let Some(choice) = chunk
                    .get("choices")
                    .and_then(Value::as_array)
                    .and_then(|c| c.first())
                else {
                    continue;
                };
                if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                    finish_reason = Some(reason.to_string());
                }
                let Some(delta) = choice.get("delta") else {
                    continue;
                };
                if let Some(t) = delta.get("content").and_then(Value::as_str) {
                    text.push_str(t);
                }
                if let Some(t) = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(Value::as_str)
                {
                    reasoning.push_str(t);
                }
                if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                        while tool_calls.len() <= index {
                            tool_calls.push(serde_json::json!({
                                "id": "",
                                "type": "function",
                                "function": {"name": "", "arguments": ""}
                            }));
                        }
                        let slot = &mut tool_calls[index];
                        if let Some(call_id) = call.get("id").and_then(Value::as_str) {
                            slot["id"] = Value::String(call_id.to_string());
                        }
                        if let Some(f) = call.get("function") {
                            if let Some(name) = f.get("name").and_then(Value::as_str) {
                                if !name.is_empty() {
                                    slot["function"]["name"] = Value::String(name.to_string());
                                }
                            }
                            if let Some(args) = f.get("arguments").and_then(Value::as_str) {
                                let existing = slot["function"]["arguments"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_string();
                                slot["function"]["arguments"] =
                                    Value::String(format!("{existing}{args}"));
                            }
                        }
                    }
                }
            }

            let mut message = Map::new();
            message.insert("role".into(), Value::String("assistant".into()));
            message.insert("content".into(), Value::String(text));
            if !reasoning.is_empty() {
                message.insert("reasoning_content".into(), Value::String(reasoning));
            }
            if !tool_calls.is_empty() {
                message.insert("tool_calls".into(), Value::Array(tool_calls));
            }

            let mut out = Map::new();
            out.insert("id".into(), Value::String(id));
            out.insert("object".into(), Value::String("chat.completion".into()));
            out.insert("created".into(), Value::from(now_unix()));
            out.insert("model".into(), Value::String(model));
            out.insert(
                "choices".into(),
                Value::Array(vec![serde_json::json!({
                    "index": 0,
                    "message": Value::Object(message),
                    "finish_reason": finish_reason.unwrap_or_else(|| "stop".into()),
                })]),
            );
            if let Some(usage) = usage {
                out.insert("usage".into(), usage);
            }
            Ok(Value::Object(out))
        }

        // Anthropic upstream stream → one `message` object.
        Format::Claude => {
            let mut state = crate::translator::response_anthropic_to_openai::ClaudeToOpenAiStream::new(
                upstream_model,
                now_unix(),
            );
            let mut text = String::new();
            let mut thinking = String::new();
            let mut tools: Vec<(String, String, String)> = Vec::new();

            while let Some(event) = events.next().await {
                let event = event.map_err(|e| CoreError::Transport(e.to_string()))?;
                let parsed = crate::wire::anthropic::StreamEvent::parse(&event.data)
                    .map_err(|e| CoreError::Protocol(format!("bad Anthropic event: {e}")))?;
                let Some(parsed) = parsed else { continue };
                // Reuse the streaming state machine so the fold and the stream
                // agree on ids, indices and usage math.
                for chunk in state.on_event(&parsed) {
                    for choice in &chunk.choices {
                        if let Some(t) = &choice.delta.content {
                            text.push_str(t);
                        }
                        if let Some(t) = &choice.delta.reasoning_content {
                            thinking.push_str(t);
                        }
                        for tc in choice.delta.tool_calls.iter().flatten() {
                            let idx = tc.index as usize;
                            while tools.len() <= idx {
                                tools.push((String::new(), String::new(), String::new()));
                            }
                            if let Some(id) = &tc.id {
                                tools[idx].0 = id.clone();
                            }
                            if let Some(f) = &tc.function {
                                if let Some(name) = &f.name {
                                    tools[idx].1 = name.clone();
                                }
                                if let Some(args) = &f.arguments {
                                    tools[idx].2.push_str(args);
                                }
                            }
                        }
                    }
                }
            }

            let mut content: Vec<Value> = Vec::new();
            if !thinking.is_empty() {
                content.push(serde_json::json!({"type": "thinking", "thinking": thinking}));
            }
            if !text.is_empty() {
                content.push(serde_json::json!({"type": "text", "text": text}));
            }
            for (id, name, args) in tools {
                let input: Value =
                    serde_json::from_str(&args).unwrap_or_else(|_| serde_json::json!({}));
                content.push(serde_json::json!({
                    "type": "tool_use", "id": id, "name": name, "input": input
                }));
            }

            let stop_reason = state
                .finish_reason()
                .map(crate::wire::anthropic::openai_finish_to_claude_stop)
                .unwrap_or_else(|| "end_turn".into());
            let usage = state
                .usage()
                .map(response_anthropic_to_openai::openai_usage_to_claude)
                .unwrap_or_default();

            // `state.id()` is the OpenAI-shaped `chatcmpl-…` id it emitted;
            // strip back to the Anthropic `msg_…` form this body must carry.
            Ok(serde_json::json!({
                "id": format!("msg_{}", state.id().trim_start_matches("chatcmpl-")),
                "type": "message",
                "role": "assistant",
                "model": upstream_model,
                "content": content,
                "stop_reason": stop_reason,
                "stop_sequence": Value::Null,
                "usage": usage,
            }))
        }
    }
}

/// Execute a prepared request as a stream.
pub async fn execute_streaming(
    executor: &dyn Executor,
    prepared: PreparedRequest,
    client: ClientDialect,
) -> Result<StreamingResponse, CoreError> {
    let response: UpstreamResponse = executor.execute(&prepared.spec, prepared.body.clone()).await?;
    if !response.is_success() {
        // Error bodies are small and JSON in every dialect we support, so read
        // them to build a proper error instead of streaming a broken frame.
        let err = match response.body {
            Some(stream) => read_error_body(response.status, stream).await,
            None => response.into_error(),
        };
        return Err(err);
    }

    let Some(body) = response.body else {
        // Upstream ignored `stream:true` and answered with JSON. Degrade to a
        // single-frame stream so the client's SSE parser still works.
        let json = response
            .json
            .ok_or_else(|| CoreError::Protocol("upstream returned neither stream nor JSON".into()))?;
        let completion = translate_completion(json, prepared.path, client, &prepared.client_model)?;
        let frame = match client {
            ClientDialect::OpenAiChat => format!(
                "data: {}\n\ndata: [DONE]\n\n",
                serde_json::to_string(&single_chunk_from_completion(&completion))
                    .unwrap_or_default()
            ),
            ClientDialect::AnthropicMessages => {
                crate::translator::response_openai_to_anthropic::event(
                    "message",
                    completion.clone(),
                )
            }
        };
        let meter = StreamMeter::new();
        let stream = futures::stream::once(async move { Ok::<_, CoreError>(bytes::Bytes::from(frame)) });
        return Ok(StreamingResponse {
            stream: Box::pin(stream),
            meter,
            resolved: prepared.resolved,
            client_model: prepared.client_model,
            content_type: content_type_for(client),
        });
    };

    let translator = StreamTranslator::new(
        prepared.path,
        prepared.client_model.clone(),
        now_unix(),
    );
    let meter = StreamMeter::new();
    let stream = translate_stream(body, translator, meter.clone());

    Ok(StreamingResponse {
        stream: Box::pin(stream),
        meter,
        resolved: prepared.resolved,
        client_model: prepared.client_model,
        content_type: content_type_for(client),
    })
}

fn content_type_for(client: ClientDialect) -> &'static str {
    match client {
        ClientDialect::OpenAiChat | ClientDialect::AnthropicMessages => "text/event-stream",
    }
}

/// Wrap a complete completion object as one chunk (degraded stream path).
fn single_chunk_from_completion(completion: &Value) -> Value {
    let id = completion
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("chatcmpl-0");
    let model = completion
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let created = completion.get("created").and_then(Value::as_u64).unwrap_or(0);
    let choice = completion
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first());
    let content = choice
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .cloned()
        .unwrap_or(Value::Null);
    let finish = choice
        .and_then(|c| c.get("finish_reason"))
        .cloned()
        .unwrap_or(Value::String("stop".into()));
    serde_json::json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{"index": 0, "delta": {"role": "assistant", "content": content}, "finish_reason": finish}]
    })
}

/// Read a bounded error body from a stream.
async fn read_error_body(status: u16, stream: crate::executor::ByteStream) -> CoreError {
    use futures::StreamExt;

    const MAX_ERROR_BYTES: usize = 64 * 1024;
    let mut buf: Vec<u8> = Vec::new();
    let mut stream = stream;
    while let Some(item) = stream.next().await {
        match item {
            Ok(bytes) => {
                buf.extend_from_slice(&bytes);
                if buf.len() >= MAX_ERROR_BYTES {
                    break;
                }
            }
            Err(e) => return e,
        }
    }
    let text = String::from_utf8_lossy(&buf).to_string();
    let json = serde_json::from_str::<Value>(&text).ok();
    let message = json
        .as_ref()
        .and_then(crate::executor::extract_upstream_message)
        .unwrap_or_else(|| text.chars().take(2_000).collect());
    CoreError::upstream(status, message, Some(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::StaticExecutor;
    use serde_json::json;
    use std::collections::HashMap;

    fn resolver() -> ModelResolver {
        ModelResolver::new(HashMap::new())
    }

    fn ctx_openai(stream: bool) -> ProxyContext {
        ProxyContext::new(Some("sk-test".into()))
            .with_base_url("http://mock.local")
            .with_stream(stream)
    }

    fn ctx_anthropic(stream: bool) -> ProxyContext {
        ProxyContext::new(Some("sk-ant".into()))
            .with_base_url("http://mock.local")
            .with_stream(stream)
    }

    #[tokio::test]
    async fn openai_request_to_claude_provider_is_translated() {
        let body: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "anthropic/claude-3-5-sonnet",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 100
        }))
        .unwrap();
        let prepared = prepare_openai(&resolver(), &body, &ctx_openai(false)).unwrap();
        assert_eq!(prepared.path, TranslationPath::OpenAiToClaude);
        assert_eq!(prepared.spec.url, "http://mock.local/v1/messages");
        assert_eq!(prepared.spec.api_key.as_deref(), Some("sk-test"));
        assert_eq!(prepared.body["model"], "claude-3-5-sonnet");
        assert!(prepared.body.get("system").is_none());
        assert_eq!(prepared.body["messages"][0]["role"], "user");
        assert_eq!(prepared.body["max_tokens"], 100);
    }

    #[tokio::test]
    async fn openai_to_openai_normalizes_model() {
        let body: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "openai/gpt-4o",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .unwrap();
        let prepared = prepare_openai(&resolver(), &body, &ctx_openai(false)).unwrap();
        assert_eq!(prepared.path, TranslationPath::OpenAiPassthrough);
        assert_eq!(prepared.body["model"], "gpt-4o");
        assert!(prepared.spec.url.ends_with("/v1/chat/completions"));
    }

    #[tokio::test]
    async fn force_stream_provider_still_streams_for_json_clients() {
        let body: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "openai/gpt-4o",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .unwrap();
        let prepared = prepare_openai(&resolver(), &body, &ctx_openai(false)).unwrap();
        // `openai` has transport.forceStream = true in the registry.
        assert!(prepared.upstream_stream);
        assert_eq!(prepared.body["stream"], true);
    }

    #[tokio::test]
    async fn anthropic_client_to_openai_provider_translates_request() {
        let body: MessagesRequest = serde_json::from_value(json!({
            "model": "openai/gpt-4o",
            "max_tokens": 50,
            "system": "be nice",
            "messages": [{"role": "user", "content": "hello"}]
        }))
        .unwrap();
        let prepared = prepare_anthropic(&resolver(), &body, &ctx_anthropic(false)).unwrap();
        assert_eq!(prepared.path, TranslationPath::ClaudeToOpenAi);
        assert_eq!(prepared.body["messages"][0]["role"], "system");
        assert_eq!(prepared.body["model"], "gpt-4o");
    }

    #[tokio::test]
    async fn non_streaming_claude_reply_becomes_openai_json() {
        let executor = StaticExecutor::ok(
            "anthropic",
            json!({
                "id": "msg_1", "type": "message", "role": "assistant",
                "model": "claude-3-5-sonnet",
                "content": [{"type": "text", "text": "Hello!"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 5, "output_tokens": 2}
            }),
        );
        let body: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "anthropic/claude-3-5-sonnet",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .unwrap();
        let prepared = prepare_openai(&resolver(), &body, &ctx_openai(false)).unwrap();
        let done = execute_non_streaming(&executor, prepared, ClientDialect::OpenAiChat)
            .await
            .unwrap();
        assert_eq!(done.body["object"], "chat.completion");
        assert_eq!(done.body["choices"][0]["message"]["content"], "Hello!");
        assert_eq!(done.body["model"], "anthropic/claude-3-5-sonnet");
        assert_eq!(done.body["usage"]["total_tokens"], 7);
    }

    #[tokio::test]
    async fn non_streaming_openai_reply_is_passthrough() {
        let executor = StaticExecutor::ok(
            "openai",
            json!({
                "id": "chatcmpl-1", "object": "chat.completion", "created": 1,
                "model": "gpt-4o-2024-08-06",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "yo"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }),
        );
        let body: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "openai/gpt-4o",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .unwrap();
        let prepared = prepare_openai(&resolver(), &body, &ctx_openai(false)).unwrap();
        let done = execute_non_streaming(&executor, prepared, ClientDialect::OpenAiChat)
            .await
            .unwrap();
        assert_eq!(done.body["model"], "openai/gpt-4o");
        assert_eq!(done.body["choices"][0]["message"]["content"], "yo");
    }

    #[tokio::test]
    async fn upstream_error_is_mapped_with_status() {
        let executor = StaticExecutor::ok(
            "anthropic",
            json!({"error": {"type": "rate_limit_error", "message": "too many requests"}}),
        )
        .with_status(429);
        let body: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "anthropic/claude-3-5-sonnet",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .unwrap();
        let prepared = prepare_openai(&resolver(), &body, &ctx_openai(false)).unwrap();
        let err = execute_non_streaming(&executor, prepared, ClientDialect::OpenAiChat)
            .await
            .unwrap_err();
        assert_eq!(err.status(), 429);
        assert!(err.to_string().contains("too many requests"));
    }

    #[tokio::test]
    async fn unsupported_dialect_fails_with_provider_name() {
        let body: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "gemini/gemini-2.5-pro",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .unwrap();
        let err = prepare_openai(&resolver(), &body, &ctx_openai(false)).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("gemini"), "got {msg}");
        assert!(msg.contains("cannot execute"), "got {msg}");
    }

    /// The fold path is the only place a whole response is materialized, so it
    /// gets its own coverage: a Claude-format stream folded to a `message`.
    #[tokio::test]
    async fn folding_claude_stream_yields_message_with_msg_id() {
        use bytes::Bytes;
        use futures::stream;

        let events: Vec<&str> = vec![
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_fold1\",\"model\":\"claude-3-5-sonnet\",\"usage\":{\"input_tokens\":4}}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"folded\"}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        ];
        let chunks: Vec<Result<Bytes, CoreError>> =
            events.into_iter().map(|e| Ok(Bytes::from(e))).collect();
        let body: crate::executor::ByteStream = Box::new(stream::iter(chunks));

        let folded = fold_stream_to_json(body, Format::Claude, "claude-3-5-sonnet")
            .await
            .unwrap();
        assert_eq!(folded["type"], "message");
        assert_eq!(folded["id"], "msg_fold1");
        assert_eq!(folded["content"][0]["type"], "text");
        assert_eq!(folded["content"][0]["text"], "folded");
        assert_eq!(folded["stop_reason"], "end_turn");
        assert_eq!(folded["usage"]["input_tokens"], 4);
        assert_eq!(folded["usage"]["output_tokens"], 2);
    }

    /// And the same fold, then the client-side translation, keeps one prefix.
    #[tokio::test]
    async fn folded_claude_stream_translates_to_single_prefix_openai_id() {
        use bytes::Bytes;
        use futures::stream;

        let chunks: Vec<Result<Bytes, CoreError>> = vec![
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_abc\",\"model\":\"claude\",\"usage\":{\"input_tokens\":1}}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"x\"}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        ]
        .into_iter()
        .map(|e| Ok(Bytes::from(e)))
        .collect();
        let body: crate::executor::ByteStream = Box::new(stream::iter(chunks));

        let folded = fold_stream_to_json(body, Format::Claude, "claude").await.unwrap();
        let out = translate_completion(
            folded,
            TranslationPath::OpenAiToClaude,
            ClientDialect::OpenAiChat,
            "anthropic/claude",
        )
        .unwrap();
        assert_eq!(out["id"], "chatcmpl-abc");
        assert_eq!(out["object"], "chat.completion");
        assert_eq!(out["choices"][0]["message"]["content"], "x");
    }

    #[tokio::test]
    async fn unknown_model_is_rejected() {
        let body: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "fast-fallback",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .unwrap();
        assert!(prepare_openai(&resolver(), &body, &ctx_openai(false)).is_err());
    }

}
