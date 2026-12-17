//! SSE decoding + per-event translation.
//!
//! The streaming rule (docs/07 §3 rule 2): never hold the body. An upstream
//! response is decoded event-by-event, translated, re-serialized, and yielded.
//! Nothing here accumulates content — the only retained state is what the
//! translation itself needs (tool-call indices, token counts), which is
//! proportional to the number of tool calls, not to the response size.
//!
//! `StreamStats` exists so the server can log verified streaming metrics
//! (frames, bytes, time-to-first-frame) without buffering anything.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use serde_json::Value;

use crate::error::CoreError;
use crate::executor::ByteStream;
use crate::translator::response_anthropic_to_openai::{
    done_frame, sse_frame, ClaudeToOpenAiStream,
};
use crate::translator::response_openai_to_anthropic::{
    error_event, OpenAiToClaudeStream,
};
use crate::translator::TranslationPath;

/// Counters for one streamed request.
#[derive(Debug, Default)]
pub struct StreamStats {
    /// Upstream `data:` frames consumed.
    pub upstream_events: AtomicU64,
    /// Client-visible SSE frames produced.
    pub client_frames: AtomicU64,
    /// Bytes written to the client.
    pub bytes_out: AtomicU64,
    /// Micros from stream start to first client frame (0 = none yet).
    pub first_frame_micros: AtomicU64,
    /// True once the terminal frame was emitted.
    pub completed: AtomicU64,
}

impl StreamStats {
    pub fn snapshot(&self) -> StreamStatsSnapshot {
        StreamStatsSnapshot {
            upstream_events: self.upstream_events.load(Ordering::Relaxed),
            client_frames: self.client_frames.load(Ordering::Relaxed),
            bytes_out: self.bytes_out.load(Ordering::Relaxed),
            first_frame_micros: self.first_frame_micros.load(Ordering::Relaxed),
            completed: self.completed.load(Ordering::Relaxed) == 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamStatsSnapshot {
    pub upstream_events: u64,
    pub client_frames: u64,
    pub bytes_out: u64,
    pub first_frame_micros: u64,
    pub completed: bool,
}

/// Stateful translator that turns upstream `data:` payloads into client frames.
pub enum StreamTranslator {
    /// OpenAI → OpenAI: re-emit with the client's model echoed back.
    OpenAiPassthrough {
        client_model: String,
        emitted_done: bool,
    },
    /// Anthropic → OpenAI.
    ClaudeToOpenAi {
        state: ClaudeToOpenAiStream,
        emitted_done: bool,
    },
    /// OpenAI → Anthropic.
    OpenAiToClaude { state: OpenAiToClaudeStream },
    /// Anthropic → Anthropic: forward events verbatim, patching only the
    /// `model` echo on `message_start` so it matches what the client asked for
    /// (the same rewrite the non-streaming path applies).
    ClaudePassthrough { client_model: String },
}

impl StreamTranslator {
    /// `client_model` is echoed on every frame; the upstream model id is used
    /// only where the dialect requires it (never client-visible).
    pub fn new(
        path: TranslationPath,
        client_model: impl Into<String>,
        created: u64,
    ) -> Self {
        let client_model = client_model.into();
        match path {
            TranslationPath::OpenAiPassthrough => StreamTranslator::OpenAiPassthrough {
                client_model,
                emitted_done: false,
            },
            // OpenAI client, Anthropic upstream: the client sees its own model
            // string on every chunk, even though the upstream id may be dated.
            TranslationPath::OpenAiToClaude => StreamTranslator::ClaudeToOpenAi {
                state: ClaudeToOpenAiStream::for_client(client_model, created),
                emitted_done: false,
            },
            // Anthropic client, OpenAI upstream: same rule.
            TranslationPath::ClaudeToOpenAi => StreamTranslator::OpenAiToClaude {
                state: OpenAiToClaudeStream::new(client_model),
            },
            TranslationPath::ClaudePassthrough => StreamTranslator::ClaudePassthrough {
                client_model,
            },
        }
    }

    /// Feed one upstream SSE event: its `event:` name and `data:` payload.
    ///
    /// The name matters only for Anthropic passthrough — Anthropic clients
    /// dispatch on `event:` and would ignore a `data:`-only frame. The other
    /// directions read `type` from the JSON, so the name is unused there.
    pub fn push(&mut self, event_name: &str, data: &str) -> Result<Vec<Bytes>, CoreError> {
        match self {
            StreamTranslator::OpenAiPassthrough {
                client_model,
                emitted_done,
            } => {
                let trimmed = data.trim();
                if trimmed.is_empty() {
                    return Ok(Vec::new());
                }
                if trimmed == "[DONE]" {
                    *emitted_done = true;
                    return Ok(vec![Bytes::from_static(done_frame().as_bytes())]);
                }
                let mut value: Value = serde_json::from_str(trimmed).map_err(|e| {
                    CoreError::Protocol(format!("unparseable OpenAI chunk: {e}"))
                })?;
                if !crate::translator::openai_passthrough::normalize_openai_chunk(
                    &mut value,
                    client_model,
                ) {
                    return Ok(Vec::new());
                }
                let line = format!("data: {value}\n\n");
                Ok(vec![Bytes::from(line)])
            }

            StreamTranslator::ClaudeToOpenAi { state, emitted_done } => {
                let trimmed = data.trim();
                if trimmed == "[DONE]" {
                    return Ok(Vec::new());
                }
                let chunks = state.on_json(trimmed)?;
                let mut out = Vec::with_capacity(chunks.len() + 1);
                for chunk in chunks {
                    out.push(Bytes::from(sse_frame(&chunk)?));
                }
                // The OpenAI protocol ends with a sentinel, not a typed event.
                if state.finish_sent() && !*emitted_done {
                    out.push(Bytes::from_static(done_frame().as_bytes()));
                    *emitted_done = true;
                }
                Ok(out)
            }

            StreamTranslator::OpenAiToClaude { state } => {
                let frames = state.on_json(data)?;
                Ok(frames.into_iter().map(Bytes::from).collect())
            }

            StreamTranslator::ClaudePassthrough { client_model } => {
                let trimmed = data.trim();
                if trimmed.is_empty() {
                    return Ok(Vec::new());
                }
                // Patch the model echo on message_start only; every other event
                // is forwarded byte-for-byte (zero re-serialization).
                let payload = if event_name == "message_start" || trimmed.contains("\"message_start\"") {
                    match serde_json::from_str::<Value>(trimmed) {
                        Ok(mut v) => {
                            if let Some(msg) = v.get_mut("message").and_then(Value::as_object_mut) {
                                msg.insert("model".into(), Value::String(client_model.clone()));
                            }
                            v.to_string()
                        }
                        Err(_) => trimmed.to_string(),
                    }
                } else {
                    trimmed.to_string()
                };
                // Preserve the event name; Anthropic clients dispatch on it.
                if event_name.is_empty() {
                    Ok(vec![Bytes::from(format!("data: {payload}\n\n"))])
                } else {
                    Ok(vec![Bytes::from(format!(
                        "event: {event_name}\ndata: {payload}\n\n"
                    ))])
                }
            }
        }
    }

    /// Flush whatever the upstream left dangling (missing `[DONE]`, missing
    /// `message_stop`, …). Always called once when the byte stream ends.
    pub fn finish(&mut self) -> Result<Vec<Bytes>, CoreError> {
        let mut out = Vec::new();
        match self {
            StreamTranslator::OpenAiPassthrough { emitted_done, .. } => {
                if !*emitted_done {
                    out.push(Bytes::from_static(done_frame().as_bytes()));
                    *emitted_done = true;
                }
            }
            StreamTranslator::ClaudeToOpenAi { state, emitted_done } => {
                if !*emitted_done {
                    out.push(Bytes::from_static(done_frame().as_bytes()));
                    *emitted_done = true;
                }
                let _ = state.finish_reason();
            }
            StreamTranslator::OpenAiToClaude { state } => {
                let frames = state.finish_if_open();
                out.extend(frames.into_iter().map(Bytes::from));
            }
            StreamTranslator::ClaudePassthrough { .. } => {}
        }
        Ok(out)
    }

    /// Frame to send when the upstream failed mid-stream.
    pub fn error_frame(&self, message: &str) -> Bytes {
        match self {
            StreamTranslator::OpenAiToClaude { .. } => {
                Bytes::from(error_event(message, "api_error"))
            }
            // OpenAI clients expect an error object inside a data frame.
            _ => {
                let payload = serde_json::json!({
                    "error": {"message": message, "type": "upstream_error"}
                });
                Bytes::from(format!("data: {payload}\n\n"))
            }
        }
    }
}

/// Streaming metrics handle shared between the stream and the caller.
#[derive(Clone, Debug)]
pub struct StreamMeter {
    stats: Arc<StreamStats>,
    started: Instant,
}

impl StreamMeter {
    pub fn new() -> Self {
        StreamMeter {
            stats: Arc::new(StreamStats::default()),
            started: Instant::now(),
        }
    }

    pub fn stats(&self) -> Arc<StreamStats> {
        Arc::clone(&self.stats)
    }

    fn record(&self, bytes: &Bytes) {
        self.stats
            .client_frames
            .fetch_add(1, Ordering::Relaxed);
        self.stats
            .bytes_out
            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
        // Only the first frame sets the TTFT counter.
        let _ = self.stats.first_frame_micros.compare_exchange(
            0,
            self.started.elapsed().as_micros() as u64,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }

    fn record_upstream(&self) {
        self.stats.upstream_events.fetch_add(1, Ordering::Relaxed);
    }

    fn mark_completed(&self) {
        self.stats.completed.store(1, Ordering::Relaxed);
    }
}

impl Default for StreamMeter {
    fn default() -> Self {
        Self::new()
    }
}

/// Decode an upstream byte stream into translated client frames.
///
/// The returned stream is lazy: each upstream chunk is decoded, translated and
/// yielded before the next is pulled. A mid-stream upstream failure is turned
/// into one dialect-appropriate error frame followed by the stream ending.
pub fn translate_stream(
    upstream: ByteStream,
    translator: StreamTranslator,
    meter: StreamMeter,
) -> impl futures::Stream<Item = Result<Bytes, CoreError>> + Send {
    futures::stream::unfold(
        (Box::pin(upstream.eventsource()), translator, meter, false),
        |(mut events, mut translator, meter, done)| async move {
            if done {
                return None;
            }
            // Inner loop: upstream events that translate to nothing (pings,
            // bookkeeping deltas) must not produce empty chunks, so keep
            // pulling until there is output or the stream ends.
            loop {
                match events.next().await {
                    Some(Ok(event)) => {
                        meter.record_upstream();
                        match translator.push(&event.event, &event.data) {
                            Ok(frames) if frames.is_empty() => continue,
                            Ok(frames) => {
                                for frame in &frames {
                                    meter.record(frame);
                                }
                                return Some((
                                    Ok(frames.concat().into()),
                                    (events, translator, meter, false),
                                ));
                            }
                            Err(e) => {
                                let frame = translator.error_frame(&e.to_string());
                                meter.record(&frame);
                                return Some((Ok(frame), (events, translator, meter, true)));
                            }
                        }
                    }
                    Some(Err(e)) => {
                        let frame = translator.error_frame(&format!("upstream stream error: {e}"));
                        meter.record(&frame);
                        return Some((Ok(frame), (events, translator, meter, true)));
                    }
                    None => {
                        let frames = match translator.finish() {
                            Ok(frames) => frames,
                            Err(e) => vec![translator.error_frame(&e.to_string())],
                        };
                        meter.mark_completed();
                        if frames.is_empty() {
                            return None;
                        }
                        for frame in &frames {
                            meter.record(frame);
                        }
                        return Some((Ok(frames.concat().into()), (events, translator, meter, true)));
                    }
                }
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;

    fn byte_stream(chunks: Vec<&'static str>) -> ByteStream {
        Box::new(stream::iter(
            chunks
                .into_iter()
                .map(|c| Ok::<_, CoreError>(Bytes::from(c)))
                .collect::<Vec<_>>(),
        ))
    }

    async fn collect(stream: impl futures::Stream<Item = Result<Bytes, CoreError>>) -> String {
        futures::pin_mut!(stream);
        let mut out = String::new();
        while let Some(item) = stream.next().await {
            out.push_str(&String::from_utf8_lossy(&item.unwrap()));
        }
        out
    }

    #[tokio::test]
    async fn claude_upstream_becomes_openai_sse() {
        let upstream = byte_stream(vec![
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_a1\",\"model\":\"claude-3-5-sonnet\",\"usage\":{\"input_tokens\":3}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ]);
        let translator =
            StreamTranslator::new(TranslationPath::OpenAiToClaude, "claude-3-5-sonnet", 7);
        let meter = StreamMeter::new();
        let stats = meter.stats();
        let body = collect(translate_stream(upstream, translator, meter)).await;

        assert!(body.contains("\"object\":\"chat.completion.chunk\""));
        assert!(body.contains("\"content\":\"Hi\""));
        assert!(body.contains("\"finish_reason\":\"stop\""));
        assert!(body.ends_with("data: [DONE]\n\n"));

        let snap = stats.snapshot();
        assert!(snap.completed);
        assert!(snap.client_frames > 3);
        assert!(snap.bytes_out > 0);
        assert!(snap.first_frame_micros > 0);
    }

    #[tokio::test]
    async fn missing_done_sentinel_is_synthesized() {
        let upstream = byte_stream(vec![
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_b\",\"model\":\"m\"}}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
        ]);
        let translator = StreamTranslator::new(TranslationPath::OpenAiToClaude, "m", 1);
        let body = collect(translate_stream(upstream, translator, StreamMeter::new())).await;
        assert!(body.ends_with("data: [DONE]\n\n"));
    }

    #[tokio::test]
    async fn openai_upstream_becomes_anthropic_events() {
        let upstream = byte_stream(vec![
            "data: {\"id\":\"chatcmpl-1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"}}]}\n\n",
            "data: {\"id\":\"chatcmpl-1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Yo\"}}]}\n\n",
            "data: {\"id\":\"chatcmpl-1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ]);
        let translator = StreamTranslator::new(TranslationPath::ClaudeToOpenAi, "claude-x", 1);
        let body = collect(translate_stream(upstream, translator, StreamMeter::new())).await;

        assert!(body.contains("event: message_start"));
        assert!(body.contains("\"text_delta\""));
        assert!(body.contains("event: message_stop"));
        // Exactly one message_stop even though [DONE] follows the finish.
        assert_eq!(body.matches("event: message_stop").count(), 1);
    }

    #[tokio::test]
    async fn openai_passthrough_echoes_client_model() {
        let upstream = byte_stream(vec![
            "data: {\"id\":\"c1\",\"model\":\"gpt-4o-2024-08-06\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"a\"}}]}\n\n",
            "data: [DONE]\n\n",
        ]);
        let translator =
            StreamTranslator::new(TranslationPath::OpenAiPassthrough, "openai/gpt-4o", 1);
        let body = collect(translate_stream(upstream, translator, StreamMeter::new())).await;
        assert!(body.contains("\"model\":\"openai/gpt-4o\""));
        assert!(body.ends_with("data: [DONE]\n\n"));
        assert_eq!(body.matches("[DONE]").count(), 1);
    }

    #[tokio::test]
    async fn claude_passthrough_preserves_event_names() {
        let upstream = byte_stream(vec![
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\"}}\n\n",
            "event: ping\ndata: {\"type\":\"ping\"}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ]);
        let translator =
            StreamTranslator::new(TranslationPath::ClaudePassthrough, "anthropic/claude", 1);
        let body = collect(translate_stream(upstream, translator, StreamMeter::new())).await;
        assert!(body.contains("event: message_start\ndata: "));
        assert!(body.contains("\"model\":\"anthropic/claude\""));
        assert!(body.contains("event: ping\ndata: "));
        assert!(body.contains("event: message_stop\ndata: "));
        // Native Anthropic streams have no OpenAI sentinel.
        assert!(!body.contains("[DONE]"));
    }

    #[tokio::test]
    async fn malformed_upstream_frame_yields_error_frame() {
        let upstream = byte_stream(vec!["data: {not json}\n\n"]);
        let translator = StreamTranslator::new(TranslationPath::ClaudeToOpenAi, "m", 1);
        let body = collect(translate_stream(upstream, translator, StreamMeter::new())).await;
        assert!(body.contains("event: error"));
        assert!(body.contains("unparseable OpenAI chunk"));
    }
}
